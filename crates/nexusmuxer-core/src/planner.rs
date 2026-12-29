use crate::dag::{DagExecutionPlan, ExecutableNode, PipeProducerSpec};
use crate::scratch::{
    normalize_path_key, resolve_effective_scratch_root, resolve_unique_dir_path,
    resolve_unique_file_path, ScratchManager,
};
use nexusmuxer_protocol::{
    AudioTranscodeSpec, AutoCropResult, ContainerFormat, CropBox, DemuxSidecarKind,
    DemuxSidecarSpec, DolbyVisionProfile, DvConvertTargetProfile, DvProcessingMode,
    FelBakeEncoderBackend, HardwareCapabilities, Hdr10PlusProcessingMode, HdrProcessingOp,
    JobOutputMode, JobSpec, MediaGraph, Mp4DvMuxerMode, NodeResource, OcrEngineKind,
    PaddleExecutionProvider, Rational, SpeedConversionPreset, SubtitleFormat, SubtitleOcrSpec,
    TargetAudioCodec, TargetSubtitleFormat, TargetVideoCodec, TesseractModelProfile, ToolKind,
    Track, TrackAction, TrackDetails, TrackFlagsOverride, TrackKind, TrackOperation,
    VideoCropMode, VideoEncoderBackend, VideoFpsChangeMode, VideoHdrEncodeMode, VideoRateControl,
    VideoTranscodeSpec, VisionLlmAcceleration,
};
use nexusmuxer_win32::ProcessPriority;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlanError {
    #[error("Required tool not found in toolchain: {0:?}")]
    MissingTool(ToolKind),

    #[error("Invalid track reference: input #{input}, track #{track}")]
    InvalidTrackRef { input: usize, track: u32 },

    #[error("Invalid input reference: #{0}")]
    InvalidInputIndex(usize),

    #[error("Unsupported output container: {0:?}")]
    UnsupportedContainer(ContainerFormat),

    #[error("Codec {codec:?} is not supported by encoder backend {backend:?}")]
    UnsupportedCodecForBackend {
        codec: TargetVideoCodec,
        backend: VideoEncoderBackend,
    },

    #[error("The plan produces no executable nodes")]
    EmptyPlan,

    #[error("Invalid operation: {0}")]
    InvalidOperation(String),
}

/// Supporting files (e.g. `tsmuxer.meta`, `dovi_tool` JSON configs) to be written
/// into the scratch directory before starting `DagExecutor::execute`.
#[derive(Debug, Clone)]
pub struct PreparedFile {
    pub path: PathBuf,
    pub content: String,
}

/// Pure planning result (no disk writes during dry-run).
#[derive(Debug, Clone)]
pub struct PlannedJob {
    pub dag: DagExecutionPlan,
    pub prep_files: Vec<PreparedFile>,
    pub warnings: Vec<String>,
}

/// Execution parameters passed to `JobPlanner`.
#[derive(Debug, Clone)]
pub struct PlannerOptions {
    pub default_scratch_root: PathBuf,
    pub max_parallel_cpu: usize,
    pub max_parallel_gpu: usize,
    pub priority: ProcessPriority,
    /// Precomputed GPU hardware auto-crop results, indexed by `(source_input_index, source_track_index)`.
    pub detected_crops: HashMap<(usize, u32), AutoCropResult>,
    /// When true (default), uses an in-RAM `ffmpeg -> dovi_tool/hdr10plus_tool` pipe to avoid intermediate raw `.hevc` files.
    pub enable_streaming_pipe: bool,
    /// Detected GPU hardware capabilities used to select hardware (`--avhw`) vs software (`--avsw`)
    /// or cross-GPU FFmpeg decoding (e.g. Intel QSV AV1 decode -> NVIDIA NVENC encode).
    pub hardware: Option<HardwareCapabilities>,
}

impl Default for PlannerOptions {
    fn default() -> Self {
        Self {
            default_scratch_root: std::env::temp_dir(),
            max_parallel_cpu: crate::runner::recommended_cpu_parallelism(),
            max_parallel_gpu: 1,
            priority: ProcessPriority::BelowNormal,
            detected_crops: HashMap::new(),
            enable_streaming_pipe: true,
            hardware: None,
        }
    }
}

/// Represents a track ready for the final muxer (or already extracted in Demux mode).
struct PreparedTrack {
    source_input_index: usize,
    source_track_index: u32,
    kind: TrackKind,
    codec_hint: String,
    /// When `Some`, points to a ready/processed file on disk; when `None`, the track is copied
    /// directly from the source container (MKV fast-path / direct FFmpeg MP4 remux).
    standalone_file: Option<PathBuf>,
    /// Original container track ID (used in direct MKV fast-path).
    original_container_tid: Option<u64>,
    /// Original ffprobe stream index (used in direct FFmpeg MP4/MOV remux).
    ffprobe_stream_index: Option<u32>,
    depends_on: Vec<String>,
    language: Option<String>,
    title: Option<String>,
    is_default: Option<bool>,
    is_forced: Option<bool>,
    delay_ms: Option<i64>,
    frame_rate: Option<Rational>,
    /// Optional MKV/WebM `--sync` timestamp stretch factor `(num, den)` applied for FPS speed changes.
    timestamp_scale: Option<(u64, u64)>,
    is_copy_from_source: bool,
    attachment_file_name: Option<String>,
    attachment_mime_type: Option<String>,
    attachment_is_cover_art: bool,
    flags_override: TrackFlagsOverride,
}

fn sanitize_attachment_filename(raw: &str, fallback_idx: u32) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw)
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        format!("attachment_{fallback_idx}.bin")
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, Copy)]
struct InputSpeedRecalibration {
    #[allow(dead_code)]
    source_fps: Rational,
    #[allow(dead_code)]
    target_fps: Rational,
    /// Playback speed multiplier (`target_fps / source_fps`, e.g. `2.0` for 24 -> 48 fps).
    speed_factor: f64,
    /// Exact reduced duration/timestamp multiplier numerator (`source_fps / target_fps`).
    duration_scale_num: u64,
    /// Exact reduced duration/timestamp multiplier denominator (`source_fps / target_fps`).
    duration_scale_den: u64,
    preserve_audio_pitch: bool,
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

fn compute_input_recalibration(
    source_fps: Rational,
    target_fps: Rational,
    preserve_audio_pitch: bool,
) -> Option<InputSpeedRecalibration> {
    if source_fps.num == 0 || source_fps.den == 0 || target_fps.num == 0 || target_fps.den == 0 {
        return None;
    }
    let speed_factor = (target_fps.num as f64 * source_fps.den as f64)
        / (target_fps.den as f64 * source_fps.num as f64);
    if !speed_factor.is_finite() || speed_factor <= 0.0 || (speed_factor - 1.0).abs() < 1e-6 {
        return None;
    }
    let raw_num = (source_fps.num as u128) * (target_fps.den as u128);
    let raw_den = (source_fps.den as u128) * (target_fps.num as u128);
    let g = gcd_u128(raw_num, raw_den);
    let (red_num, red_den) = (raw_num / g, raw_den / g);
    let (duration_scale_num, duration_scale_den) =
        if red_num <= u64::MAX as u128 && red_den <= u64::MAX as u128 {
            (red_num as u64, red_den as u64)
        } else {
            let scale = 1.0 / speed_factor;
            ((scale * 1_000_000.0).round().max(1.0) as u64, 1_000_000u64)
        };
    Some(InputSpeedRecalibration {
        source_fps,
        target_fps,
        speed_factor,
        duration_scale_num,
        duration_scale_den,
        preserve_audio_pitch,
    })
}

fn scale_duration_ms(ms: u64, recal: InputSpeedRecalibration) -> u64 {
    let scale = recal.duration_scale_num as f64 / recal.duration_scale_den as f64;
    ((ms as f64) * scale).round().max(1.0) as u64
}

fn scale_delay_ms(delay_ms: i64, recal: InputSpeedRecalibration) -> i64 {
    let scale = recal.duration_scale_num as f64 / recal.duration_scale_den as f64;
    ((delay_ms as f64) * scale).round() as i64
}

fn auto_recal_audio_spec(
    track: &Track,
    target_container: Option<ContainerFormat>,
    recal: InputSpeedRecalibration,
) -> AudioTranscodeSpec {
    let low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    let (ch, is_lossless, detail_br) = match &track.details {
        TrackDetails::Audio(a) => (if a.channels == 0 { 2 } else { a.channels }, a.is_lossless, None::<u64>),
        _ => (2, false, None),
    };
    let src_kbps = detail_br
        .or(track.bitrate_bps)
        .map(|bps| (bps as f64 / 1000.0).round() as u32)
        .filter(|&k| k > 0);
    let is_multich = ch > 2;

    let (target_codec, bitrate_kbps, channels) = if target_container == Some(ContainerFormat::WebM) {
        (TargetAudioCodec::Opus, Some(if is_multich { 384 } else { 192 }), None)
    } else if is_lossless
        || low.contains("flac")
        || low.contains("pcm")
        || low.contains("lpcm")
        || low.contains("wav")
        || low.contains("truehd")
        || low.contains("mlp")
        || low.contains("alac")
    {
        if matches!(target_container, None | Some(ContainerFormat::Matroska)) {
            (TargetAudioCodec::Flac, None, None)
        } else {
            (TargetAudioCodec::Eac3, Some(if is_multich { 1536 } else { 384 }), None)
        }
    } else if (low.contains("ac3") || low.contains("ac-3"))
        && !low.contains("eac3")
        && !low.contains("e-ac-3")
        && !low.contains("ac3+")
    {
        let br = src_kbps
            .map(|k| k.clamp(128, 640))
            .unwrap_or(if is_multich { 448 } else { 192 });
        (TargetAudioCodec::Ac3, Some(br), Some(ch.min(6)))
    } else if low.contains("eac3") || low.contains("e-ac-3") || low.contains("dts") {
        let br = src_kbps
            .map(|k| k.clamp(192, 1536))
            .unwrap_or(if is_multich { 1024 } else { 384 });
        (TargetAudioCodec::Eac3, Some(br), None)
    } else if low.contains("aac") {
        let br = src_kbps
            .map(|k| k.clamp(128, 512))
            .unwrap_or(if is_multich { 384 } else { 256 });
        (TargetAudioCodec::Aac, Some(br), None)
    } else if low.contains("opus") || low.contains("vorbis") {
        if matches!(target_container, Some(ContainerFormat::MpegTs | ContainerFormat::M2ts)) {
            (TargetAudioCodec::Aac, Some(if is_multich { 384 } else { 256 }), None)
        } else {
            (TargetAudioCodec::Opus, Some(if is_multich { 384 } else { 192 }), None)
        }
    } else {
        (TargetAudioCodec::Eac3, Some(if is_multich { 1024 } else { 384 }), None)
    };

    AudioTranscodeSpec {
        target_codec,
        bitrate_kbps,
        channels,
        sample_rate_hz: None,
        speed_conversion: Some(nexusmuxer_protocol::AudioSpeedConversion {
            mode: SpeedConversionPreset::CustomFactor {
                factor: recal.speed_factor,
            },
            preserve_pitch: recal.preserve_audio_pitch,
        }),
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Mp4MuxerDecision {
    pub use_mp4box: bool,
    #[allow(dead_code)]
    pub outputs_dolby_vision: bool,
    pub ffmpeg_dv_fast_remux_active: bool,
    pub fallback_reason: Option<String>,
}

/// Resolves whether an MP4/MOV mux job uses GPAC `MP4Box` or single-pass `FFmpeg`.
///
/// Non-DV MP4/MOV remuxes always use single-pass `FFmpeg` stream-copy so MPEG-TS/MKV PTS, DTS,
/// CTTS, and Open-GOP CRA sync entries are preserved.
///
/// When the output contains Dolby Vision video:
/// - `Mp4DvMuxerMode::Mp4Box` (default) always routes through `MP4Box`.
/// - `Mp4DvMuxerMode::FfmpegFastRemux` routes through single-pass `FFmpeg` only when ALL gates
///   pass: target container is `.mp4` (not `.mov`), action is `Copy`, source is a multi-track
///   container (not a raw elementary bitstream), and the DV profile is single-layer Profile 5 or
///   8.x. Otherwise it falls back automatically to `MP4Box` with a descriptive reason.
pub(crate) fn resolve_mp4_muxer_decision(
    spec: &JobSpec,
    graphs: &[MediaGraph],
) -> Mp4MuxerDecision {
    let (target_container, mp4_dv_muxer) = match &spec.output {
        JobOutputMode::Mux {
            target_container: c @ (ContainerFormat::Mp4 | ContainerFormat::Mov),
            mp4_dv_muxer,
            ..
        } => (*c, *mp4_dv_muxer),
        _ => return Mp4MuxerDecision::default(),
    };

    let mut any_outputs_dv = false;
    let mut fallback_reason: Option<String> = None;

    for op in &spec.track_ops {
        if matches!(op.action, TrackAction::Drop) {
            continue;
        }
        let Some(graph) = graphs.get(op.source_input_index) else {
            continue;
        };
        let Some(track) = graph
            .tracks
            .iter()
            .find(|t| t.index == op.source_track_index)
        else {
            continue;
        };
        if track.kind != TrackKind::Video {
            continue;
        }
        let dv_profile = match &track.details {
            TrackDetails::Video(v) => v.hdr.dolby_vision.as_ref().map(|dv| dv.profile),
            _ => None,
        };
        let has_dv = dv_profile.is_some();
        let outputs_dv = match &op.action {
            TrackAction::ProcessHdr(
                HdrProcessingOp::ConvertDv7To81 { .. }
                | HdrProcessingOp::BakeDv7FelTo81 { .. }
                | HdrProcessingOp::ConvertHdr10PlusToDv81
                | HdrProcessingOp::InjectRpu { .. },
            ) => true,
            TrackAction::ProcessHdr(HdrProcessingOp::StripDolbyVisionToHdr10) => false,
            TrackAction::ProcessHdr(HdrProcessingOp::ExtractRpuOnly { .. }) => false,
            TrackAction::ProcessHdr(HdrProcessingOp::DemuxDvLayers { .. }) => false,
            TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
                dolby_vision,
                hdr10_plus,
            }) => {
                if matches!(hdr10_plus, Hdr10PlusProcessingMode::ConvertToDv81 { .. }) {
                    true
                } else {
                    match dolby_vision {
                        DvProcessingMode::ConvertProfile { .. }
                        | DvProcessingMode::BakeDv7FelTo81 { .. }
                        | DvProcessingMode::InjectRpu { .. }
                        | DvProcessingMode::MuxExternalEl { .. } => true,
                        DvProcessingMode::Strip => false,
                        DvProcessingMode::Keep => has_dv,
                    }
                }
            }
            TrackAction::TranscodeVideo(v) => {
                v.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr
                    && v.codec == TargetVideoCodec::Hevc
                    && has_dv
            }
            TrackAction::Copy | TrackAction::ProcessHdr(HdrProcessingOp::StripHdr10Plus) => has_dv,
            _ => false,
        };
        if !outputs_dv {
            continue;
        }

        any_outputs_dv = true;
        if mp4_dv_muxer == Mp4DvMuxerMode::FfmpegFastRemux && fallback_reason.is_none() {
            if target_container != ContainerFormat::Mp4 {
                fallback_reason = Some(
                    "FFmpeg MOV muxer does not write dvcC/dvvC boxes; falling back to MP4Box."
                        .into(),
                );
            } else if !matches!(op.action, TrackAction::Copy) {
                fallback_reason = Some(format!(
                    "Video track #{} is processed or re-encoded to a raw elementary stream without container-level DV configuration; falling back to MP4Box to write dvcC/dvvC boxes.",
                    track.index
                ));
            } else if !graph.container.is_container() {
                fallback_reason = Some(format!(
                    "Input #{} is a raw elementary stream without container-level DV configuration; falling back to MP4Box to write dvcC/dvvC boxes.",
                    op.source_input_index
                ));
            } else if !matches!(
                dv_profile,
                Some(
                    DolbyVisionProfile::Profile5
                        | DolbyVisionProfile::Profile8_1
                        | DolbyVisionProfile::Profile8_2
                        | DolbyVisionProfile::Profile8_4
                )
            ) {
                fallback_reason = Some(format!(
                    "Dolby Vision {:?} on track #{} is not eligible for FFmpeg single-pass Fast Remux (supported: Profile 5 and 8.x); falling back to MP4Box.",
                    dv_profile, track.index
                ));
            }
        }
    }

    if !any_outputs_dv {
        return Mp4MuxerDecision::default();
    }

    match mp4_dv_muxer {
        Mp4DvMuxerMode::Mp4Box => Mp4MuxerDecision {
            use_mp4box: true,
            outputs_dolby_vision: true,
            ffmpeg_dv_fast_remux_active: false,
            fallback_reason: None,
        },
        Mp4DvMuxerMode::FfmpegFastRemux => {
            if fallback_reason.is_none() {
                Mp4MuxerDecision {
                    use_mp4box: false,
                    outputs_dolby_vision: true,
                    ffmpeg_dv_fast_remux_active: true,
                    fallback_reason: None,
                }
            } else {
                Mp4MuxerDecision {
                    use_mp4box: true,
                    outputs_dolby_vision: true,
                    ffmpeg_dv_fast_remux_active: false,
                    fallback_reason,
                }
            }
        }
    }
}

/// Returns `true` when an MP4/MOV mux job requires GPAC `MP4Box`.
#[allow(dead_code)]
pub(crate) fn needs_mp4box_for_mp4(spec: &JobSpec, graphs: &[MediaGraph]) -> bool {
    resolve_mp4_muxer_decision(spec, graphs).use_mp4box
}

pub struct JobPlanner;

impl JobPlanner {
    /// Transforms a validated `JobSpec` and its input `MediaGraph`s into a `PlannedJob`
    /// complete with DAG nodes, dependencies, atomic `.part` commits, and supporting files (`.meta`/JSON).
    pub fn plan(
        spec: &JobSpec,
        graphs: &[MediaGraph],
        tool_paths: &HashMap<ToolKind, PathBuf>,
        options: &PlannerOptions,
    ) -> Result<PlannedJob, PlanError> {
        let scratch_root = resolve_effective_scratch_root(spec, &options.default_scratch_root);
        let job_id = if spec.job_id.trim().is_empty() {
            ScratchManager::generate_job_id()
        } else {
            spec.job_id.clone()
        };

        let scratch_preview = ScratchManager::new(&scratch_root, &job_id);
        let workspace = scratch_preview.workspace_dir().to_path_buf();

        let mut builder = PlanBuilder {
            spec,
            graphs,
            tool_paths,
            options,
            workspace: workspace.clone(),
            nodes: Vec::new(),
            prep_files: Vec::new(),
            warnings: Vec::new(),
            extracted_raw_cache: HashMap::new(),
            mkv_track_demux_meta: HashMap::new(),
            reserved_demux_outputs: HashSet::new(),
            input_recalibrations: HashMap::new(),
        };

        // Pre-scan inputs for active GPU video transcodes requesting ChangeDuration FPS speed change.
        for op in &spec.track_ops {
            let TrackAction::TranscodeVideo(vspec) = &op.action else {
                continue;
            };
            if vspec.fps_mode != VideoFpsChangeMode::ChangeDuration {
                continue;
            }
            let Some(target_fps) = vspec.target_fps else {
                continue;
            };
            let Some(track) = graphs
                .get(op.source_input_index)
                .and_then(|g| g.tracks.iter().find(|t| t.index == op.source_track_index))
            else {
                continue;
            };
            let source_fps_opt = match &track.details {
                TrackDetails::Video(v) => v
                    .frame_rate
                    .filter(|r| crate::inspector::is_sane_video_fps(*r)),
                _ => None,
            }
            .or(op.frame_rate_override);
            if let Some(src_fps) = source_fps_opt {
                if let Some(recal) =
                    compute_input_recalibration(src_fps, target_fps, vspec.preserve_audio_pitch)
                {
                    builder
                        .input_recalibrations
                        .insert(op.source_input_index, recal);
                }
            }
        }

        let is_demux_mode = matches!(spec.output, JobOutputMode::Demux { .. });
        let mp4_decision = resolve_mp4_muxer_decision(spec, graphs);
        let use_mp4box = mp4_decision.use_mp4box;
        if let Some(reason) = &mp4_decision.fallback_reason {
            builder.warnings.push(reason.clone());
        }
        let requires_elementary_for_copy = use_mp4box;
        let has_explicit_chapter_op = spec.track_ops.iter().any(|op| {
            graphs
                .get(op.source_input_index)
                .and_then(|g| g.tracks.iter().find(|t| t.index == op.source_track_index))
                .is_some_and(|t| t.kind == TrackKind::Chapters)
        });
        let has_explicit_attachment_op = spec.track_ops.iter().any(|op| {
            graphs
                .get(op.source_input_index)
                .and_then(|g| g.tracks.iter().find(|t| t.index == op.source_track_index))
                .is_some_and(|t| t.kind == TrackKind::Attachment)
        });

        let mut prepared_tracks: Vec<PreparedTrack> = Vec::new();

        for (op_idx, op) in spec.track_ops.iter().enumerate() {
            if matches!(op.action, TrackAction::Drop) {
                continue;
            }
            let prepared = builder.plan_track_operation(
                op_idx,
                op,
                is_demux_mode,
                requires_elementary_for_copy,
            )?;
            if let Some(pt) = prepared {
                prepared_tracks.push(pt);
            }
        }

        let final_output_path = match &spec.output {
            JobOutputMode::Mux {
                output_path,
                target_container,
                title,
                keep_chapters,
                keep_attachments,
                external_chapters_input,
                mp4_faststart,
                mp4_dv_muxer: _,
            } => {
                let effective_out = resolve_unique_file_path(output_path, &HashSet::new());
                if effective_out != *output_path {
                    builder.warnings.push(format!(
                        "Output '{}' already exists; automatically renamed to '{}'.",
                        output_path.display(),
                        effective_out.display()
                    ));
                }
                match target_container {
                    ContainerFormat::Matroska | ContainerFormat::WebM => {
                        builder.plan_mkvmerge_mux(
                            &effective_out,
                            *target_container == ContainerFormat::WebM,
                            title.as_deref(),
                            *keep_chapters,
                            *keep_attachments,
                            *external_chapters_input,
                            has_explicit_chapter_op,
                            has_explicit_attachment_op,
                            &prepared_tracks,
                        )?;
                    }
                    ContainerFormat::Mp4 | ContainerFormat::Mov => {
                        if use_mp4box {
                            builder.plan_mp4box_mux(
                                &effective_out,
                                *keep_chapters,
                                *external_chapters_input,
                                has_explicit_chapter_op,
                                &prepared_tracks,
                            )?;
                        } else {
                            builder.plan_ffmpeg_mp4_mux(
                                &effective_out,
                                *target_container == ContainerFormat::Mov,
                                title.as_deref(),
                                *keep_chapters,
                                *external_chapters_input,
                                has_explicit_chapter_op,
                                *mp4_faststart,
                                mp4_decision.ffmpeg_dv_fast_remux_active,
                                &prepared_tracks,
                            )?;
                        }
                    }
                    ContainerFormat::MpegTs | ContainerFormat::M2ts => {
                        builder.plan_tsmuxer_mux(
                            &effective_out,
                            *target_container == ContainerFormat::M2ts,
                            false,
                            false,
                            &prepared_tracks,
                        )?;
                    }
                    other => return Err(PlanError::UnsupportedContainer(*other)),
                }
                Some(effective_out)
            }
            JobOutputMode::Bluray {
                output_path,
                as_iso,
            } => {
                let effective_out = if *as_iso {
                    resolve_unique_file_path(output_path, &HashSet::new())
                } else {
                    resolve_unique_dir_path(output_path, &HashSet::new())
                };
                if effective_out != *output_path {
                    builder.warnings.push(format!(
                        "Output '{}' already exists; automatically renamed to '{}'.",
                        output_path.display(),
                        effective_out.display()
                    ));
                }
                builder.plan_tsmuxer_mux(&effective_out, true, true, *as_iso, &prepared_tracks)?;
                Some(effective_out)
            }
            JobOutputMode::Demux {
                output_dir,
                filename_prefix,
                extract_chapters,
                extract_attachments,
                extract_rpu,
                extract_hdr10_plus,
                sidecars,
            } => {
                builder.plan_demux_sidecars(output_dir, filename_prefix.as_deref(), sidecars)?;
                builder.plan_demux_extras(
                    output_dir,
                    filename_prefix.as_deref(),
                    *extract_chapters,
                    *extract_attachments,
                    *extract_rpu,
                    *extract_hdr10_plus,
                    has_explicit_chapter_op,
                    has_explicit_attachment_op,
                )?;
                Some(output_dir.clone())
            }
            JobOutputMode::PatchMkvInPlace {
                target_path,
                segment_title,
                clear_segment_title,
                save_undo_snapshot,
            } => {
                let mkvpropedit_bin = builder.tool(ToolKind::MkvPropEdit)?;
                let mut v = 0usize;
                let mut a = 0usize;
                let mut s = 0usize;
                let mut selectors: HashMap<u32, String> = HashMap::new();
                if let Some(g0) = graphs.first() {
                    for t in &g0.tracks {
                        match t.kind {
                            TrackKind::Video => {
                                v += 1;
                                selectors.insert(t.index, format!("v{v}"));
                            }
                            TrackKind::Audio => {
                                a += 1;
                                selectors.insert(t.index, format!("a{a}"));
                            }
                            TrackKind::Subtitle => {
                                s += 1;
                                selectors.insert(t.index, format!("s{s}"));
                            }
                            _ => {}
                        }
                    }
                }
                let track_edits = spec
                    .track_ops
                    .iter()
                    .filter(|op| op.source_input_index == 0)
                    .filter_map(|op| {
                        let sel = selectors.get(&op.source_track_index)?.clone();
                        Some(nexusmuxer_protocol::MkvPatchTrackEdit {
                            selector: sel,
                            source_track_index: op.source_track_index,
                            set_title: op.override_title.clone(),
                            clear_title: false,
                            set_language_ietf: op.override_language.clone(),
                            set_default: op.set_default,
                            set_forced: op.set_forced,
                            set_flags: op.set_flags,
                        })
                    })
                    .collect();
                let patch_spec = nexusmuxer_protocol::MkvHeaderPatchSpec {
                    target_path: target_path.clone(),
                    segment_title: segment_title.clone(),
                    clear_segment_title: *clear_segment_title,
                    track_edits,
                    replace_chapters_file: None,
                    delete_chapters: false,
                    delete_attachment_ids: Vec::new(),
                    add_attachments: Vec::new(),
                    save_undo_snapshot: *save_undo_snapshot,
                };
                let args = crate::mkv_patcher::build_mkvpropedit_args(&patch_spec)
                    .map_err(|e| PlanError::InvalidOperation(e.to_string()))?;
                builder.nodes.push(ExecutableNode {
                    id: "patch_mkv_in_place".into(),
                    label: "In-place MKV header patch (mkvpropedit)".into(),
                    tool: ToolKind::MkvPropEdit,
                    resource: NodeResource::CpuIo,
                    program: mkvpropedit_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: Vec::new(),
                    expected_outputs: vec![target_path.clone()],
                    atomic_commits: Vec::new(),
                    duration_hint_ms: None,
                });
                Some(target_path.clone())
            }
        };

        if builder.nodes.is_empty() {
            return Err(PlanError::EmptyPlan);
        }

        builder.coalesce_demux_nodes();

        let demux_output_dir = match &spec.output {
            JobOutputMode::Demux { output_dir, .. } => Some(output_dir.clone()),
            _ => None,
        };
        let bluray_folder_output = match &spec.output {
            JobOutputMode::Bluray { as_iso: false, .. } => final_output_path.clone(),
            _ => None,
        };

        let dag = DagExecutionPlan {
            job_id,
            scratch_root,
            final_output_path,
            demux_output_dir,
            bluray_folder_output,
            cleanup_policy: spec.cleanup_policy,
            max_parallel_cpu: options.max_parallel_cpu.max(1),
            max_parallel_gpu: options.max_parallel_gpu.max(1),
            priority: options.priority,
            nodes: builder.nodes,
        };

        Ok(PlannedJob {
            dag,
            prep_files: builder.prep_files,
            warnings: builder.warnings,
        })
    }
}

#[derive(Debug, Clone)]
struct MkvTrackDemuxMeta {
    ffprobe_stream_index: u32,
    track_kind: TrackKind,
    codec_id: String,
    codec_name: String,
    ext: &'static str,
    part_path: PathBuf,
    ffmpeg_fast_eligible: bool,
}

struct PlanBuilder<'a> {
    spec: &'a JobSpec,
    graphs: &'a [MediaGraph],
    tool_paths: &'a HashMap<ToolKind, PathBuf>,
    options: &'a PlannerOptions,
    workspace: PathBuf,
    nodes: Vec<ExecutableNode>,
    prep_files: Vec<PreparedFile>,
    warnings: Vec<String>,
    /// Raw extraction cache `(input_idx, track_idx) -> (node_id, output_path)` to avoid
    /// extracting the same HEVC stream twice (e.g. video + extract_rpu).
    extracted_raw_cache: HashMap<(usize, u32), (Option<String>, PathBuf)>,
    /// Metadata for `mkvextract tracks` nodes eligible for the `ffmpeg` fast-path
    /// when all tracks extracted from the same MKV are HEVC/H.264/AC3/EAC3.
    mkv_track_demux_meta: HashMap<String, MkvTrackDemuxMeta>,
    /// Tracks already-claimed demux output paths within the same job to avoid collisions.
    reserved_demux_outputs: HashSet<String>,
    /// Per-input speed/duration recalibrations triggered by GPU video FPS changes (`ChangeDuration`).
    input_recalibrations: HashMap<usize, InputSpeedRecalibration>,
}

impl<'a> PlanBuilder<'a> {
    fn tool(&self, kind: ToolKind) -> Result<PathBuf, PlanError> {
        self.tool_paths
            .get(&kind)
            .cloned()
            .ok_or(PlanError::MissingTool(kind))
    }

    fn get_graph_and_track(&self, input_idx: usize, track_idx: u32) -> Result<(&'a MediaGraph, &'a Track), PlanError> {
        let graph = self
            .graphs
            .get(input_idx)
            .ok_or(PlanError::InvalidInputIndex(input_idx))?;
        let track = graph
            .tracks
            .iter()
            .find(|t| t.index == track_idx)
            .ok_or(PlanError::InvalidTrackRef {
                input: input_idx,
                track: track_idx,
            })?;
        Ok((graph, track))
    }

    fn demux_prefix(&self) -> String {
        if let JobOutputMode::Demux {
            filename_prefix: Some(pref),
            ..
        } = &self.spec.output
        {
            if !pref.trim().is_empty() {
                return pref.trim().to_string();
            }
        }
        self.graphs
            .first()
            .and_then(|g| g.path.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("nexmux")
            .to_string()
    }

    fn claim_demux_file(&mut self, desired: PathBuf) -> PathBuf {
        let is_vobsub = desired
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("sub"));
        let mut effective_reserved = self.reserved_demux_outputs.clone();
        if is_vobsub {
            // Keep VobSub .sub and sibling .idx paired when resolving collisions.
            let sibling_idx = desired.with_extension("idx");
            let idx_occupied = effective_reserved.contains(&normalize_path_key(&sibling_idx))
                || std::fs::symlink_metadata(&sibling_idx).is_ok()
                || std::fs::symlink_metadata(ScratchManager::part_path_preserving_ext(&sibling_idx))
                    .is_ok();
            if idx_occupied {
                effective_reserved.insert(normalize_path_key(&desired));
            }
        }
        let mut resolved = resolve_unique_file_path(&desired, &effective_reserved);
        if is_vobsub {
            loop {
                let sibling_idx = resolved.with_extension("idx");
                let idx_occupied = self
                    .reserved_demux_outputs
                    .contains(&normalize_path_key(&sibling_idx))
                    || std::fs::symlink_metadata(&sibling_idx).is_ok()
                    || std::fs::symlink_metadata(ScratchManager::part_path_preserving_ext(
                        &sibling_idx,
                    ))
                    .is_ok();
                if !idx_occupied {
                    break;
                }
                effective_reserved.insert(normalize_path_key(&resolved));
                let next = resolve_unique_file_path(&resolved, &effective_reserved);
                if next == resolved {
                    break;
                }
                resolved = next;
            }
            self.reserved_demux_outputs
                .insert(normalize_path_key(&resolved.with_extension("idx")));
        }
        self.reserved_demux_outputs
            .insert(normalize_path_key(&resolved));
        resolved
    }

    fn claim_demux_dir(&mut self, desired: PathBuf) -> PathBuf {
        let resolved = resolve_unique_dir_path(&desired, &self.reserved_demux_outputs);
        self.reserved_demux_outputs
            .insert(normalize_path_key(&resolved));
        resolved
    }

    fn demux_target_path(&mut self, op: &TrackOperation, track: &Track, ext: &str) -> PathBuf {
        let out_dir = match &self.spec.output {
            JobOutputMode::Demux { output_dir, .. } => output_dir.clone(),
            _ => return self.workspace.clone(),
        };
        let desired = if let Some(custom) = &op.demux_filename_override {
            out_dir.join(custom)
        } else {
            let prefix = self.demux_prefix();
            let kind_tag = match track.kind {
                TrackKind::Video => "video",
                TrackKind::Audio => "audio",
                TrackKind::Subtitle => "sub",
                TrackKind::Chapters => "chapters",
                TrackKind::Attachment => "attachment",
            };
            let lang = op
                .override_language
                .as_deref()
                .or(track.language.as_deref())
                .unwrap_or("und");
            let safe_lang: String = lang
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            out_dir.join(format!(
                "{prefix}_t{:02}_{kind_tag}_{safe_lang}.{ext}",
                track.index
            ))
        };
        self.claim_demux_file(desired)
    }

    /// Builds an `ffmpeg` producer that extracts the Annex-B HEVC stream to `stdout` (`-`)
    /// for in-RAM streaming into `dovi_tool` or `hdr10plus_tool`.
    fn try_hevc_pipe_producer(
        &self,
        input_idx: usize,
        track_idx: u32,
    ) -> Result<Option<PipeProducerSpec>, PlanError> {
        if !self.options.enable_streaming_pipe {
            return Ok(None);
        }
        // If the raw stream was already extracted to disk for another node, reuse that file.
        if self
            .extracted_raw_cache
            .contains_key(&(input_idx, track_idx))
        {
            return Ok(None);
        }
        let (graph, track) = self.get_graph_and_track(input_idx, track_idx)?;
        if !graph.container.is_container() {
            return Ok(None);
        }
        let Some(ffmpeg_bin) = self.tool_paths.get(&ToolKind::Ffmpeg).cloned() else {
            return Ok(None);
        };
        let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
        let args = vec![
            "-nostdin".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "warning".into(),
            "-stats".into(),
            "-threads".into(),
            "0".into(),
            "-i".into(),
            graph.path.display().to_string(),
            "-map".into(),
            format!("0:{stream_idx}"),
            "-c:v".into(),
            "copy".into(),
            "-bsf:v".into(),
            "hevc_mp4toannexb".into(),
            "-f".into(),
            "hevc".into(),
            "-".into(),
        ];
        Ok(Some(PipeProducerSpec {
            tool: ToolKind::Ffmpeg,
            program: ffmpeg_bin,
            args,
            working_dir: None,
        }))
    }

    fn ensure_raw_extracted(
        &mut self,
        input_idx: usize,
        track_idx: u32,
        explicit_dest: Option<PathBuf>,
    ) -> Result<(Option<String>, PathBuf), PlanError> {
        if explicit_dest.is_none() {
            if let Some(cached) = self.extracted_raw_cache.get(&(input_idx, track_idx)) {
                return Ok(cached.clone());
            }
        }

        let (graph, track) = self.get_graph_and_track(input_idx, track_idx)?;
        if graph.container.is_standalone_component() && explicit_dest.is_none() {
            let res = (None, graph.path.clone());
            self.extracted_raw_cache
                .insert((input_idx, track_idx), res.clone());
            return Ok(res);
        }

        let ext = elementary_extension_for_track(track);
        let dest = explicit_dest.unwrap_or_else(|| {
            self.workspace
                .join(format!("demux_in{input_idx}_t{track_idx}.{ext}"))
        });
        let part = ScratchManager::part_path_preserving_ext(&dest);
        let node_id = format!("demux_in{input_idx}_t{track_idx}_{}", self.nodes.len());

        let use_mkvextract = matches!(
            graph.container,
            ContainerFormat::Matroska | ContainerFormat::WebM
        ) && track.container_track_id.is_some()
            && self.tool_paths.contains_key(&ToolKind::MkvExtract);

        if use_mkvextract {
            let bin = self.tool(ToolKind::MkvExtract)?;
            let tid = track.container_track_id.unwrap();
            let args = vec![
                "--ui-language".into(),
                "en".into(),
                graph.path.display().to_string(),
                "tracks".into(),
                format!("{tid}:{}", part.display()),
            ];
            let is_vobsub = matches!(
                &track.details,
                TrackDetails::Subtitle(s) if s.format == SubtitleFormat::VobSub
            );
            let mut expected_outputs = vec![dest.clone()];
            let mut atomic_commits = vec![(part.clone(), dest.clone())];
            if is_vobsub {
                let idx_dest = dest.with_extension("idx");
                let idx_part = part.with_extension("idx");
                expected_outputs.push(idx_dest.clone());
                atomic_commits.push((idx_part, idx_dest));
            }
            let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
            self.mkv_track_demux_meta.insert(
                node_id.clone(),
                MkvTrackDemuxMeta {
                    ffprobe_stream_index: stream_idx,
                    track_kind: track.kind,
                    codec_id: track.codec_id.clone(),
                    codec_name: track.codec_name.clone(),
                    ext,
                    part_path: part.clone(),
                    ffmpeg_fast_eligible: is_ffmpeg_fast_demux_track(track, ext),
                },
            );
            self.nodes.push(ExecutableNode {
                id: node_id.clone(),
                label: format!("Demux track #{} ({}) via mkvextract", track.index, track.codec_name),
                tool: ToolKind::MkvExtract,
                resource: NodeResource::CpuIo,
                program: bin,
                args,
                working_dir: None,
                pipe_producer: None,
                depends_on: Vec::new(),
                expected_outputs,
                atomic_commits,
                duration_hint_ms: graph.duration_ms,
            });
        } else {
            let bin = self.tool(ToolKind::Ffmpeg)?;
            let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
            let mut args = vec![
                "-nostdin".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "warning".into(),
                "-stats".into(),
                "-y".into(),
                "-threads".into(),
                "0".into(),
                "-i".into(),
                graph.path.display().to_string(),
                "-map".into(),
                format!("0:{stream_idx}"),
            ];
            let codec_low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
            let sub_format = match &track.details {
                TrackDetails::Subtitle(s) => Some(s.format),
                _ => None,
            };
            let is_mov_text = codec_low.contains("mov_text")
                || codec_low.contains("tx3g")
                || codec_low.contains("timed text")
                || sub_format == Some(SubtitleFormat::Ttxt);
            let transcode_sub_to_srt = track.kind == TrackKind::Subtitle
                && (is_mov_text || sub_format == Some(SubtitleFormat::Unknown));

            if transcode_sub_to_srt {
                args.extend(["-c:s".into(), "srt".into(), "-f".into(), "srt".into()]);
            } else {
                args.extend(["-c".into(), "copy".into()]);
                if track.kind == TrackKind::Video {
                    if codec_low.contains("hevc")
                        || codec_low.contains("h265")
                        || codec_low.contains("h.265")
                    {
                        args.extend([
                            "-bsf:v".into(),
                            "hevc_mp4toannexb".into(),
                            "-f".into(),
                            "hevc".into(),
                        ]);
                    } else if codec_low.contains("avc")
                        || codec_low.contains("h264")
                        || codec_low.contains("h.264")
                    {
                        args.extend([
                            "-bsf:v".into(),
                            "h264_mp4toannexb".into(),
                            "-f".into(),
                            "h264".into(),
                        ]);
                    }
                } else if track.kind == TrackKind::Subtitle {
                    match ext {
                        "sup" => args.extend(["-f".into(), "sup".into()]),
                        "srt" => args.extend(["-f".into(), "srt".into()]),
                        "ass" => args.extend(["-f".into(), "ass".into()]),
                        "vtt" => args.extend(["-f".into(), "webvtt".into()]),
                        _ => {}
                    }
                }
            }
            args.push(part.display().to_string());

            self.nodes.push(ExecutableNode {
                id: node_id.clone(),
                label: format!("Demux track #{} ({}) via ffmpeg", track.index, track.codec_name),
                tool: ToolKind::Ffmpeg,
                resource: NodeResource::CpuIo,
                program: bin,
                args,
                working_dir: None,
                pipe_producer: None,
                depends_on: Vec::new(),
                expected_outputs: vec![dest.clone()],
                atomic_commits: vec![(part, dest.clone())],
                duration_hint_ms: graph.duration_ms,
            });
        }

        let res = (Some(node_id), dest);
        self.extracted_raw_cache
            .entry((input_idx, track_idx))
            .or_insert_with(|| res.clone());
        Ok(res)
    }

    fn plan_track_operation(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        is_demux_mode: bool,
        requires_elementary_for_copy: bool,
    ) -> Result<Option<PreparedTrack>, PlanError> {
        let (graph, track) = self.get_graph_and_track(op.source_input_index, op.source_track_index)?;
        let duration_ms = graph.duration_ms;

        let effective_lang = op
            .override_language
            .clone()
            .or_else(|| track.language.clone());
        let effective_title = op.override_title.clone().or_else(|| track.title.clone());
        let effective_fps = op.frame_rate_override.or_else(|| match &track.details {
            TrackDetails::Video(v) => v.frame_rate,
            _ => None,
        });
        let recal_opt = self
            .input_recalibrations
            .get(&op.source_input_index)
            .copied();
        let is_mkv_output = matches!(
            self.spec.output,
            JobOutputMode::Mux {
                target_container: ContainerFormat::Matroska | ContainerFormat::WebM,
                ..
            }
        );
        let target_container_opt = match &self.spec.output {
            JobOutputMode::Mux {
                target_container, ..
            } => Some(*target_container),
            _ => None,
        };

        // Attach standalone files directly (e.g. external cover art / font dragged into Workflow)
        if graph.container == ContainerFormat::AttachmentFile {
            let att_details = match &track.details {
                TrackDetails::Attachment(a) => a.clone(),
                _ => nexusmuxer_protocol::AttachmentTrackDetails {
                    file_name: track
                        .title
                        .clone()
                        .unwrap_or_else(|| format!("attachment_{}.bin", track.index)),
                    mime_type: None,
                    size_bytes: None,
                    description: None,
                    is_cover_art: false,
                    width: None,
                    height: None,
                },
            };
            let safe_name = sanitize_attachment_filename(&att_details.file_name, track.index);
            return Ok(Some(PreparedTrack {
                source_input_index: op.source_input_index,
                source_track_index: track.index,
                kind: TrackKind::Attachment,
                codec_hint: track.codec_id.clone(),
                standalone_file: Some(graph.path.clone()),
                original_container_tid: None,
                ffprobe_stream_index: None,
                depends_on: Vec::new(),
                language: None,
                title: effective_title,
                is_default: None,
                is_forced: None,
                delay_ms: None,
                frame_rate: None,
                timestamp_scale: None,
                is_copy_from_source: false,
                attachment_file_name: Some(safe_name),
                attachment_mime_type: att_details.mime_type,
                attachment_is_cover_art: att_details.is_cover_art,
                flags_override: TrackFlagsOverride::default(),
            }));
        }

        match &op.action {
            TrackAction::Drop => Ok(None),

            TrackAction::Copy => {
                if track.kind == TrackKind::Chapters {
                    let chap_delay = match (op.delay_ms_override, recal_opt) {
                        (Some(d), Some(recal)) => Some(scale_delay_ms(d, recal)),
                        (d, _) => d,
                    };
                    if is_demux_mode {
                        let out_dir = match &self.spec.output {
                            JobOutputMode::Demux { output_dir, .. } => output_dir.clone(),
                            _ => self.workspace.clone(),
                        };
                        let prefix = self.demux_prefix();
                        if matches!(
                            graph.container,
                            ContainerFormat::Matroska | ContainerFormat::WebM
                        ) {
                            let mkvextract_bin = self.tool(ToolKind::MkvExtract)?;
                            let raw_dest = op
                                .demux_filename_override
                                .as_ref()
                                .map(|n| out_dir.join(n))
                                .unwrap_or_else(|| out_dir.join(format!("{prefix}_chapters.xml")));
                            let dest = self.claim_demux_file(raw_dest);
                            let part = ScratchManager::part_path_preserving_ext(&dest);
                            self.nodes.push(ExecutableNode {
                                id: format!("demux_chapters_op{op_idx}"),
                                label: "Extract XML chapters (mkvextract)".into(),
                                tool: ToolKind::MkvExtract,
                                resource: NodeResource::CpuIo,
                                program: mkvextract_bin,
                                args: vec![
                                    "--ui-language".into(),
                                    "en".into(),
                                    graph.path.display().to_string(),
                                    "chapters".into(),
                                    part.display().to_string(),
                                ],
                                working_dir: None,
                                pipe_producer: None,
                                depends_on: Vec::new(),
                                expected_outputs: vec![dest.clone()],
                                atomic_commits: vec![(part, dest)],
                                duration_hint_ms: None,
                            });
                        } else if graph.container.is_container() {
                            let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                            let raw_dest = op
                                .demux_filename_override
                                .as_ref()
                                .map(|n| out_dir.join(n))
                                .unwrap_or_else(|| out_dir.join(format!("{prefix}_chapters.txt")));
                            let dest = self.claim_demux_file(raw_dest);
                            let part = ScratchManager::part_path_preserving_ext(&dest);
                            self.nodes.push(ExecutableNode {
                                id: format!("demux_chapters_op{op_idx}"),
                                label: "Extract chapters metadata (ffmpeg)".into(),
                                tool: ToolKind::Ffmpeg,
                                resource: NodeResource::CpuIo,
                                program: ffmpeg_bin,
                                args: vec![
                                    "-nostdin".into(),
                                    "-hide_banner".into(),
                                    "-loglevel".into(),
                                    "warning".into(),
                                    "-y".into(),
                                    "-i".into(),
                                    graph.path.display().to_string(),
                                    "-f".into(),
                                    "ffmetadata".into(),
                                    part.display().to_string(),
                                ],
                                working_dir: None,
                                pipe_producer: None,
                                depends_on: Vec::new(),
                                expected_outputs: vec![dest.clone()],
                                atomic_commits: vec![(part, dest)],
                                duration_hint_ms: None,
                            });
                        } else {
                            self.warnings.push(
                                "Standalone chapters file is already extracted; skipping demux copy."
                                    .into(),
                            );
                        }
                        return Ok(None);
                    }

                    let standalone_file = if graph.container == ContainerFormat::ChaptersFile {
                        Some(graph.path.clone())
                    } else {
                        None
                    };
                    return Ok(Some(PreparedTrack {
                        source_input_index: op.source_input_index,
                        source_track_index: track.index,
                        kind: TrackKind::Chapters,
                        codec_hint: track.codec_id.clone(),
                        standalone_file,
                        original_container_tid: None,
                        ffprobe_stream_index: None,
                        depends_on: Vec::new(),
                        language: effective_lang,
                        title: effective_title,
                        is_default: None,
                        is_forced: None,
                        delay_ms: chap_delay,
                        frame_rate: None,
                        timestamp_scale: None,
                        is_copy_from_source: graph.container.is_container(),
                        attachment_file_name: None,
                        attachment_mime_type: None,
                        attachment_is_cover_art: false,
                        flags_override: op.set_flags,
                    }));
                }

                if track.kind == TrackKind::Attachment {
                    let att_details = match &track.details {
                        TrackDetails::Attachment(a) => a.clone(),
                        _ => nexusmuxer_protocol::AttachmentTrackDetails {
                            file_name: track
                                .title
                                .clone()
                                .unwrap_or_else(|| format!("attachment_{}.bin", track.index)),
                            mime_type: None,
                            size_bytes: None,
                            description: None,
                            is_cover_art: false,
                            width: None,
                            height: None,
                        },
                    };
                    let safe_name =
                        sanitize_attachment_filename(&att_details.file_name, track.index);

                    if is_demux_mode {
                        let out_dir = match &self.spec.output {
                            JobOutputMode::Demux { output_dir, .. } => output_dir.clone(),
                            _ => self.workspace.clone(),
                        };
                        let raw_dest = op
                            .demux_filename_override
                            .as_ref()
                            .map(|n| out_dir.join(n))
                            .unwrap_or_else(|| out_dir.join(&safe_name));
                        let dest = self.claim_demux_file(raw_dest);
                        let part = ScratchManager::part_path_preserving_ext(&dest);

                        if matches!(
                            graph.container,
                            ContainerFormat::Matroska | ContainerFormat::WebM
                        ) {
                            if let Some(att_id) = track.container_track_id {
                                let mkvextract_bin = self.tool(ToolKind::MkvExtract)?;
                                self.nodes.push(ExecutableNode {
                                    id: format!("demux_attachment_op{op_idx}"),
                                    label: format!("Extract attachment '{safe_name}' (mkvextract)"),
                                    tool: ToolKind::MkvExtract,
                                    resource: NodeResource::CpuIo,
                                    program: mkvextract_bin,
                                    args: vec![
                                        "--ui-language".into(),
                                        "en".into(),
                                        graph.path.display().to_string(),
                                        "attachments".into(),
                                        format!("{att_id}:{}", part.display()),
                                    ],
                                    working_dir: None,
                                    pipe_producer: None,
                                    depends_on: Vec::new(),
                                    expected_outputs: vec![dest.clone()],
                                    atomic_commits: vec![(part, dest)],
                                    duration_hint_ms: None,
                                });
                            }
                        } else if let Some(stream_idx) = track.ffprobe_stream_index {
                            let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                            if att_details.is_cover_art {
                                self.nodes.push(ExecutableNode {
                                    id: format!("demux_attachment_op{op_idx}"),
                                    label: format!("Extract cover art '{safe_name}' (ffmpeg)"),
                                    tool: ToolKind::Ffmpeg,
                                    resource: NodeResource::CpuIo,
                                    program: ffmpeg_bin,
                                    args: vec![
                                        "-nostdin".into(),
                                        "-hide_banner".into(),
                                        "-loglevel".into(),
                                        "warning".into(),
                                        "-y".into(),
                                        "-i".into(),
                                        graph.path.display().to_string(),
                                        "-map".into(),
                                        format!("0:{stream_idx}"),
                                        "-c:v".into(),
                                        "copy".into(),
                                        "-frames:v".into(),
                                        "1".into(),
                                        "-update".into(),
                                        "1".into(),
                                        part.display().to_string(),
                                    ],
                                    working_dir: None,
                                    pipe_producer: None,
                                    depends_on: Vec::new(),
                                    expected_outputs: vec![dest.clone()],
                                    atomic_commits: vec![(part, dest)],
                                    duration_hint_ms: None,
                                });
                            } else {
                                self.nodes.push(ExecutableNode {
                                    id: format!("demux_attachment_op{op_idx}"),
                                    label: format!("Extract attachment '{safe_name}' (ffmpeg)"),
                                    tool: ToolKind::Ffmpeg,
                                    resource: NodeResource::CpuIo,
                                    program: ffmpeg_bin,
                                    args: vec![
                                        "-nostdin".into(),
                                        "-hide_banner".into(),
                                        "-loglevel".into(),
                                        "warning".into(),
                                        "-y".into(),
                                        format!("-dump_attachment:{stream_idx}"),
                                        part.display().to_string(),
                                        "-i".into(),
                                        graph.path.display().to_string(),
                                    ],
                                    working_dir: None,
                                    pipe_producer: None,
                                    depends_on: Vec::new(),
                                    expected_outputs: vec![dest.clone()],
                                    atomic_commits: vec![(part, dest)],
                                    duration_hint_ms: None,
                                });
                            }
                        } else {
                            self.warnings.push(format!(
                                "Attachment #{} ('{safe_name}') cannot be extracted from {:?}.",
                                track.index, graph.container
                            ));
                        }
                        return Ok(None);
                    }

                    // Mux mode for attachments / cover art
                    match target_container_opt {
                        Some(ContainerFormat::Matroska | ContainerFormat::WebM) => {
                            if matches!(
                                graph.container,
                                ContainerFormat::Matroska | ContainerFormat::WebM
                            ) && track.container_track_id.is_some()
                            {
                                return Ok(Some(PreparedTrack {
                                    source_input_index: op.source_input_index,
                                    source_track_index: track.index,
                                    kind: TrackKind::Attachment,
                                    codec_hint: track.codec_id.clone(),
                                    standalone_file: None,
                                    original_container_tid: track.container_track_id,
                                    ffprobe_stream_index: track.ffprobe_stream_index,
                                    depends_on: Vec::new(),
                                    language: None,
                                    title: effective_title,
                                    is_default: None,
                                    is_forced: None,
                                    delay_ms: None,
                                    frame_rate: None,
                                    timestamp_scale: None,
                                    is_copy_from_source: true,
                                    attachment_file_name: Some(safe_name),
                                    attachment_mime_type: att_details.mime_type,
                                    attachment_is_cover_art: att_details.is_cover_art,
                                    flags_override: TrackFlagsOverride::default(),
                                }));
                            }
                            if let Some(stream_idx) = track.ffprobe_stream_index {
                                let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                                let tmp_path = self
                                    .workspace
                                    .join(format!("att_op{op_idx}_{safe_name}"));
                                let node_id = format!("extract_att_op{op_idx}");
                                let args = if att_details.is_cover_art {
                                    vec![
                                        "-nostdin".into(),
                                        "-hide_banner".into(),
                                        "-loglevel".into(),
                                        "warning".into(),
                                        "-y".into(),
                                        "-i".into(),
                                        graph.path.display().to_string(),
                                        "-map".into(),
                                        format!("0:{stream_idx}"),
                                        "-c:v".into(),
                                        "copy".into(),
                                        "-frames:v".into(),
                                        "1".into(),
                                        "-update".into(),
                                        "1".into(),
                                        tmp_path.display().to_string(),
                                    ]
                                } else {
                                    vec![
                                        "-nostdin".into(),
                                        "-hide_banner".into(),
                                        "-loglevel".into(),
                                        "warning".into(),
                                        "-y".into(),
                                        format!("-dump_attachment:{stream_idx}"),
                                        tmp_path.display().to_string(),
                                        "-i".into(),
                                        graph.path.display().to_string(),
                                    ]
                                };
                                self.nodes.push(ExecutableNode {
                                    id: node_id.clone(),
                                    label: format!("Extract attachment '{safe_name}' (ffmpeg)"),
                                    tool: ToolKind::Ffmpeg,
                                    resource: NodeResource::CpuIo,
                                    program: ffmpeg_bin,
                                    args,
                                    working_dir: None,
                                    pipe_producer: None,
                                    depends_on: Vec::new(),
                                    expected_outputs: vec![tmp_path.clone()],
                                    atomic_commits: Vec::new(),
                                    duration_hint_ms: None,
                                });
                                return Ok(Some(PreparedTrack {
                                    source_input_index: op.source_input_index,
                                    source_track_index: track.index,
                                    kind: TrackKind::Attachment,
                                    codec_hint: track.codec_id.clone(),
                                    standalone_file: Some(tmp_path),
                                    original_container_tid: None,
                                    ffprobe_stream_index: None,
                                    depends_on: vec![node_id],
                                    language: None,
                                    title: effective_title,
                                    is_default: None,
                                    is_forced: None,
                                    delay_ms: None,
                                    frame_rate: None,
                                    timestamp_scale: None,
                                    is_copy_from_source: false,
                                    attachment_file_name: Some(safe_name),
                                    attachment_mime_type: att_details.mime_type,
                                    attachment_is_cover_art: att_details.is_cover_art,
                                    flags_override: TrackFlagsOverride::default(),
                                }));
                            }
                            return Ok(None);
                        }
                        Some(ContainerFormat::Mp4 | ContainerFormat::Mov) => {
                            if !att_details.is_cover_art {
                                self.warnings.push(format!(
                                    "Skipping non-image attachment #{} ('{safe_name}') for MP4/MOV output.",
                                    track.index
                                ));
                                return Ok(None);
                            }
                            let is_mkv_src = matches!(
                                graph.container,
                                ContainerFormat::Matroska | ContainerFormat::WebM
                            );
                            if !requires_elementary_for_copy && !is_mkv_src {
                                // Direct FFmpeg MP4/MOV remux of embedded cover art
                                return Ok(Some(PreparedTrack {
                                    source_input_index: op.source_input_index,
                                    source_track_index: track.index,
                                    kind: TrackKind::Attachment,
                                    codec_hint: track.codec_id.clone(),
                                    standalone_file: None,
                                    original_container_tid: track.container_track_id,
                                    ffprobe_stream_index: track.ffprobe_stream_index,
                                    depends_on: Vec::new(),
                                    language: None,
                                    title: effective_title,
                                    is_default: None,
                                    is_forced: None,
                                    delay_ms: None,
                                    frame_rate: None,
                                    timestamp_scale: None,
                                    is_copy_from_source: true,
                                    attachment_file_name: Some(safe_name),
                                    attachment_mime_type: att_details.mime_type,
                                    attachment_is_cover_art: true,
                                    flags_override: TrackFlagsOverride::default(),
                                }));
                            }
                            let tmp_path = self
                                .workspace
                                .join(format!("cover_op{op_idx}_{safe_name}"));
                            let node_id = format!("extract_cover_op{op_idx}");
                            if is_mkv_src {
                                let Some(att_id) = track.container_track_id else {
                                    return Ok(None);
                                };
                                let mkvextract_bin = self.tool(ToolKind::MkvExtract)?;
                                self.nodes.push(ExecutableNode {
                                    id: node_id.clone(),
                                    label: format!("Extract cover art '{safe_name}' (mkvextract)"),
                                    tool: ToolKind::MkvExtract,
                                    resource: NodeResource::CpuIo,
                                    program: mkvextract_bin,
                                    args: vec![
                                        "--ui-language".into(),
                                        "en".into(),
                                        graph.path.display().to_string(),
                                        "attachments".into(),
                                        format!("{att_id}:{}", tmp_path.display()),
                                    ],
                                    working_dir: None,
                                    pipe_producer: None,
                                    depends_on: Vec::new(),
                                    expected_outputs: vec![tmp_path.clone()],
                                    atomic_commits: Vec::new(),
                                    duration_hint_ms: None,
                                });
                            } else if let Some(stream_idx) = track.ffprobe_stream_index {
                                let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                                self.nodes.push(ExecutableNode {
                                    id: node_id.clone(),
                                    label: format!("Extract cover art '{safe_name}' (ffmpeg)"),
                                    tool: ToolKind::Ffmpeg,
                                    resource: NodeResource::CpuIo,
                                    program: ffmpeg_bin,
                                    args: vec![
                                        "-nostdin".into(),
                                        "-hide_banner".into(),
                                        "-loglevel".into(),
                                        "warning".into(),
                                        "-y".into(),
                                        "-i".into(),
                                        graph.path.display().to_string(),
                                        "-map".into(),
                                        format!("0:{stream_idx}"),
                                        "-c:v".into(),
                                        "copy".into(),
                                        "-frames:v".into(),
                                        "1".into(),
                                        "-update".into(),
                                        "1".into(),
                                        tmp_path.display().to_string(),
                                    ],
                                    working_dir: None,
                                    pipe_producer: None,
                                    depends_on: Vec::new(),
                                    expected_outputs: vec![tmp_path.clone()],
                                    atomic_commits: Vec::new(),
                                    duration_hint_ms: None,
                                });
                            } else {
                                return Ok(None);
                            }
                            return Ok(Some(PreparedTrack {
                                source_input_index: op.source_input_index,
                                source_track_index: track.index,
                                kind: TrackKind::Attachment,
                                codec_hint: track.codec_id.clone(),
                                standalone_file: Some(tmp_path),
                                original_container_tid: None,
                                ffprobe_stream_index: None,
                                depends_on: vec![node_id],
                                language: None,
                                title: effective_title,
                                is_default: None,
                                is_forced: None,
                                delay_ms: None,
                                frame_rate: None,
                                timestamp_scale: None,
                                is_copy_from_source: false,
                                attachment_file_name: Some(safe_name),
                                attachment_mime_type: att_details.mime_type,
                                attachment_is_cover_art: true,
                                flags_override: TrackFlagsOverride::default(),
                            }));
                        }
                        _ => {
                            self.warnings.push(format!(
                                "Skipping attachment #{} ('{safe_name}'): unsupported in target container.",
                                track.index
                            ));
                            return Ok(None);
                        }
                    }
                }

                if track.kind == TrackKind::Audio {
                    if let Some(recal) = recal_opt {
                        let auto_spec = auto_recal_audio_spec(track, target_container_opt, recal);
                        let (out_path, deps, codec_hint) = self.plan_audio_transcode(
                            op_idx,
                            op,
                            graph,
                            track,
                            &auto_spec,
                            is_demux_mode,
                            Some(recal),
                        )?;
                        self.warnings.push(format!(
                            "Audio track #{} ({}) automatically re-encoded to {:?} at {:.5}x speed ({}) to match video FPS change.",
                            track.index,
                            track.codec_name,
                            auto_spec.target_codec,
                            recal.speed_factor,
                            if recal.preserve_audio_pitch {
                                "pitch preserved"
                            } else {
                                "pitch shifted"
                            }
                        ));
                        return Ok(Some(PreparedTrack {
                            source_input_index: op.source_input_index,
                            source_track_index: track.index,
                            kind: TrackKind::Audio,
                            codec_hint,
                            standalone_file: Some(out_path),
                            original_container_tid: None,
                            ffprobe_stream_index: None,
                            depends_on: deps,
                            language: effective_lang,
                            title: effective_title,
                            is_default: op.set_default.or(Some(track.is_default)),
                            is_forced: op.set_forced,
                            delay_ms: op.delay_ms_override.map(|d| scale_delay_ms(d, recal)),
                            frame_rate: None,
                            timestamp_scale: None,
                            is_copy_from_source: false,
                            attachment_file_name: None,
                            attachment_mime_type: None,
                            attachment_is_cover_art: false,
                            flags_override: op.set_flags,
                        }));
                    }
                }

                let sub_ts_scale = if track.kind == TrackKind::Subtitle && is_mkv_output {
                    recal_opt.map(|r| (r.duration_scale_num, r.duration_scale_den))
                } else {
                    None
                };
                let effective_delay = if track.kind == TrackKind::Subtitle {
                    match (op.delay_ms_override, recal_opt) {
                        (Some(d), Some(r)) => Some(scale_delay_ms(d, r)),
                        (d, _) => d,
                    }
                } else {
                    op.delay_ms_override
                };

                if track.kind == TrackKind::Subtitle && !is_mkv_output {
                    if let Some(recal) = recal_opt {
                        let is_graphical = matches!(
                            &track.details,
                            TrackDetails::Subtitle(s) if s.is_graphical
                        );
                        if !is_graphical {
                            let (out_path, deps, codec_hint) = self.plan_subtitle_retime(
                                op_idx,
                                op,
                                track,
                                recal,
                                is_demux_mode,
                            )?;
                            return Ok(Some(PreparedTrack {
                                source_input_index: op.source_input_index,
                                source_track_index: track.index,
                                kind: TrackKind::Subtitle,
                                codec_hint,
                                standalone_file: Some(out_path),
                                original_container_tid: None,
                                ffprobe_stream_index: None,
                                depends_on: deps,
                                language: effective_lang,
                                title: effective_title,
                                is_default: op.set_default.or(Some(track.is_default)),
                                is_forced: op.set_forced.or(Some(track.is_forced)),
                                delay_ms: effective_delay,
                                frame_rate: None,
                                timestamp_scale: None,
                                is_copy_from_source: false,
                                attachment_file_name: None,
                                attachment_mime_type: None,
                                attachment_is_cover_art: false,
                                flags_override: op.set_flags,
                            }));
                        } else {
                            self.warnings.push(format!(
                                "Subtitle track #{} ({}) is graphical and cannot be retimed outside Matroska/WebM without OCR; keeping original timestamps.",
                                track.index, track.codec_name
                            ));
                        }
                    }
                }

                if is_demux_mode {
                    let ext = elementary_extension_for_track(track);
                    let dest = self.demux_target_path(op, track, ext);
                    let (dep, out_path) = self.ensure_raw_extracted(
                        op.source_input_index,
                        op.source_track_index,
                        Some(dest),
                    )?;
                    return Ok(Some(PreparedTrack {
                        source_input_index: op.source_input_index,
                        source_track_index: track.index,
                        kind: track.kind,
                        codec_hint: track.codec_id.clone(),
                        standalone_file: Some(out_path),
                        original_container_tid: track.container_track_id,
                        ffprobe_stream_index: track.ffprobe_stream_index,
                        depends_on: dep.into_iter().collect(),
                        language: effective_lang,
                        title: effective_title,
                        is_default: op.set_default,
                        is_forced: op.set_forced,
                        delay_ms: effective_delay,
                        frame_rate: effective_fps,
                        timestamp_scale: sub_ts_scale,
                        is_copy_from_source: false,
                        attachment_file_name: None,
                        attachment_mime_type: None,
                        attachment_is_cover_art: false,
                        flags_override: op.set_flags,
                    }));
                }

                let mkv_needs_fallback_extract = is_mkv_output
                    && graph.container.is_container()
                    && track.container_track_id.is_none();

                if (requires_elementary_for_copy || mkv_needs_fallback_extract)
                    && graph.container.is_container()
                {
                    let (dep, out_path) =
                        self.ensure_raw_extracted(op.source_input_index, op.source_track_index, None)?;
                    return Ok(Some(PreparedTrack {
                        source_input_index: op.source_input_index,
                        source_track_index: track.index,
                        kind: track.kind,
                        codec_hint: track.codec_id.clone(),
                        standalone_file: Some(out_path),
                        original_container_tid: track.container_track_id,
                        ffprobe_stream_index: track.ffprobe_stream_index,
                        depends_on: dep.into_iter().collect(),
                        language: effective_lang,
                        title: effective_title,
                        is_default: op.set_default,
                        is_forced: op.set_forced,
                        delay_ms: effective_delay,
                        frame_rate: effective_fps,
                        timestamp_scale: sub_ts_scale,
                        is_copy_from_source: false,
                        attachment_file_name: None,
                        attachment_mime_type: None,
                        attachment_is_cover_art: false,
                        flags_override: op.set_flags,
                    }));
                }

                let standalone_file = if graph.container.is_standalone_component() {
                    Some(graph.path.clone())
                } else {
                    None
                };

                Ok(Some(PreparedTrack {
                    source_input_index: op.source_input_index,
                    source_track_index: track.index,
                    kind: track.kind,
                    codec_hint: track.codec_id.clone(),
                    standalone_file,
                    original_container_tid: track.container_track_id,
                    ffprobe_stream_index: track.ffprobe_stream_index,
                    depends_on: Vec::new(),
                    language: effective_lang,
                    title: effective_title,
                    is_default: op.set_default,
                    is_forced: op.set_forced,
                    delay_ms: effective_delay,
                    frame_rate: effective_fps,
                    timestamp_scale: sub_ts_scale,
                    is_copy_from_source: true,
                    attachment_file_name: None,
                    attachment_mime_type: None,
                    attachment_is_cover_art: false,
                    flags_override: op.set_flags,
                }))
            }

            TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
                dolby_vision: DvProcessingMode::Keep,
                hdr10_plus: Hdr10PlusProcessingMode::Keep,
            }) => {
                let copy_op = TrackOperation {
                    action: TrackAction::Copy,
                    ..op.clone()
                };
                self.plan_track_operation(
                    op_idx,
                    &copy_op,
                    is_demux_mode,
                    requires_elementary_for_copy,
                )
            }

            TrackAction::ProcessHdr(hdr_op) => {
                let (out_path, deps, produces_video_stream) = self.plan_hdr_pipeline(
                    op_idx,
                    op,
                    track,
                    hdr_op,
                    is_demux_mode,
                    duration_ms,
                )?;
                if !produces_video_stream {
                    return Ok(None);
                }
                Ok(Some(PreparedTrack {
                    source_input_index: op.source_input_index,
                    source_track_index: track.index,
                    kind: TrackKind::Video,
                    codec_hint: "V_MPEGH/ISO/HEVC".into(),
                    standalone_file: Some(out_path),
                    original_container_tid: None,
                    ffprobe_stream_index: None,
                    depends_on: deps,
                    language: effective_lang,
                    title: effective_title,
                    is_default: op.set_default.or(Some(track.is_default)),
                    is_forced: op.set_forced,
                    delay_ms: op.delay_ms_override,
                    frame_rate: effective_fps,
                    timestamp_scale: None,
                    is_copy_from_source: false,
                    attachment_file_name: None,
                    attachment_mime_type: None,
                    attachment_is_cover_art: false,
                    flags_override: op.set_flags,
                }))
            }

            TrackAction::TranscodeVideo(vspec) => {
                let (out_path, deps, codec_hint) = self.plan_video_transcode(
                    op_idx,
                    op,
                    graph,
                    track,
                    vspec,
                    is_demux_mode,
                )?;
                let video_fps = vspec.target_fps.or(effective_fps);
                Ok(Some(PreparedTrack {
                    source_input_index: op.source_input_index,
                    source_track_index: track.index,
                    kind: TrackKind::Video,
                    codec_hint,
                    standalone_file: Some(out_path),
                    original_container_tid: None,
                    ffprobe_stream_index: None,
                    depends_on: deps,
                    language: effective_lang,
                    title: effective_title,
                    is_default: op.set_default.or(Some(track.is_default)),
                    is_forced: op.set_forced,
                    delay_ms: op.delay_ms_override,
                    frame_rate: video_fps,
                    timestamp_scale: None,
                    is_copy_from_source: false,
                    attachment_file_name: None,
                    attachment_mime_type: None,
                    attachment_is_cover_art: false,
                    flags_override: op.set_flags,
                }))
            }

            TrackAction::TranscodeAudio(aspec) => {
                let (effective_aspec, applied_recal, effective_delay) = if let Some(recal) = recal_opt {
                    if aspec.speed_conversion.is_none() {
                        let mut cloned = aspec.clone();
                        cloned.speed_conversion = Some(nexusmuxer_protocol::AudioSpeedConversion {
                            mode: SpeedConversionPreset::CustomFactor {
                                factor: recal.speed_factor,
                            },
                            preserve_pitch: recal.preserve_audio_pitch,
                        });
                        (
                            std::borrow::Cow::Owned(cloned),
                            Some(recal),
                            op.delay_ms_override.map(|d| scale_delay_ms(d, recal)),
                        )
                    } else {
                        self.warnings.push(format!(
                            "Audio track #{} already defines a manual speed conversion; skipping automatic video FPS speed recalibration.",
                            track.index
                        ));
                        (std::borrow::Cow::Borrowed(aspec), None, op.delay_ms_override)
                    }
                } else {
                    (std::borrow::Cow::Borrowed(aspec), None, op.delay_ms_override)
                };
                let (out_path, deps, codec_hint) = self.plan_audio_transcode(
                    op_idx,
                    op,
                    graph,
                    track,
                    effective_aspec.as_ref(),
                    is_demux_mode,
                    applied_recal,
                )?;
                Ok(Some(PreparedTrack {
                    source_input_index: op.source_input_index,
                    source_track_index: track.index,
                    kind: TrackKind::Audio,
                    codec_hint,
                    standalone_file: Some(out_path),
                    original_container_tid: None,
                    ffprobe_stream_index: None,
                    depends_on: deps,
                    language: effective_lang,
                    title: effective_title,
                    is_default: op.set_default.or(Some(track.is_default)),
                    is_forced: op.set_forced,
                    delay_ms: effective_delay,
                    frame_rate: None,
                    timestamp_scale: None,
                    is_copy_from_source: false,
                    attachment_file_name: None,
                    attachment_mime_type: None,
                    attachment_is_cover_art: false,
                    flags_override: op.set_flags,
                }))
            }

            TrackAction::ExtractAudioCore => {
                if let Some(recal) = recal_opt {
                    let auto_spec = auto_recal_audio_spec(track, target_container_opt, recal);
                    let (out_path, deps, codec_hint) = self.plan_audio_transcode(
                        op_idx,
                        op,
                        graph,
                        track,
                        &auto_spec,
                        is_demux_mode,
                        Some(recal),
                    )?;
                    self.warnings.push(format!(
                        "Audio track #{} ({}) automatically re-encoded to {:?} at {:.5}x speed ({}) instead of core extraction to match video FPS change.",
                        track.index,
                        track.codec_name,
                        auto_spec.target_codec,
                        recal.speed_factor,
                        if recal.preserve_audio_pitch {
                            "pitch preserved"
                        } else {
                            "pitch shifted"
                        }
                    ));
                    return Ok(Some(PreparedTrack {
                        source_input_index: op.source_input_index,
                        source_track_index: track.index,
                        kind: TrackKind::Audio,
                        codec_hint,
                        standalone_file: Some(out_path),
                        original_container_tid: None,
                        ffprobe_stream_index: None,
                        depends_on: deps,
                        language: effective_lang,
                        title: effective_title,
                        is_default: op.set_default.or(Some(track.is_default)),
                        is_forced: op.set_forced,
                        delay_ms: op.delay_ms_override.map(|d| scale_delay_ms(d, recal)),
                        frame_rate: None,
                        timestamp_scale: None,
                        is_copy_from_source: false,
                        attachment_file_name: None,
                        attachment_mime_type: None,
                        attachment_is_cover_art: false,
                        flags_override: op.set_flags,
                    }));
                }
                let (out_path, deps, codec_hint) =
                    self.plan_extract_audio_core(op_idx, op, graph, track, is_demux_mode)?;
                Ok(Some(PreparedTrack {
                    source_input_index: op.source_input_index,
                    source_track_index: track.index,
                    kind: TrackKind::Audio,
                    codec_hint,
                    standalone_file: Some(out_path),
                    original_container_tid: None,
                    ffprobe_stream_index: None,
                    depends_on: deps,
                    language: effective_lang,
                    title: effective_title,
                    is_default: op.set_default.or(Some(track.is_default)),
                    is_forced: op.set_forced,
                    delay_ms: op.delay_ms_override,
                    frame_rate: None,
                    timestamp_scale: None,
                    is_copy_from_source: false,
                    attachment_file_name: None,
                    attachment_mime_type: None,
                    attachment_is_cover_art: false,
                    flags_override: op.set_flags,
                }))
            }

            TrackAction::OcrSubtitle(ocr) => {
                let seconv_recal = if is_mkv_output { None } else { recal_opt };
                let sub_ts_scale = if is_mkv_output {
                    recal_opt.map(|r| (r.duration_scale_num, r.duration_scale_den))
                } else {
                    None
                };
                let effective_delay = match (op.delay_ms_override, recal_opt) {
                    (Some(d), Some(r)) => Some(scale_delay_ms(d, r)),
                    (d, _) => d,
                };
                let (out_path, deps, codec_hint) =
                    self.plan_subtitle_ocr(op_idx, op, track, ocr, is_demux_mode, seconv_recal)?;
                Ok(Some(PreparedTrack {
                    source_input_index: op.source_input_index,
                    source_track_index: track.index,
                    kind: TrackKind::Subtitle,
                    codec_hint,
                    standalone_file: Some(out_path),
                    original_container_tid: None,
                    ffprobe_stream_index: None,
                    depends_on: deps,
                    language: effective_lang,
                    title: effective_title,
                    is_default: op.set_default.or(Some(track.is_default)),
                    is_forced: op.set_forced.or(Some(track.is_forced)),
                    delay_ms: effective_delay,
                    frame_rate: None,
                    timestamp_scale: sub_ts_scale,
                    is_copy_from_source: false,
                    attachment_file_name: None,
                    attachment_mime_type: None,
                    attachment_is_cover_art: false,
                    flags_override: op.set_flags,
                }))
            }
        }
    }

    fn plan_hdr_pipeline(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        track: &Track,
        hdr_op: &HdrProcessingOp,
        is_demux_mode: bool,
        duration_ms: Option<u64>,
    ) -> Result<(PathBuf, Vec<String>, bool), PlanError> {
        let demux_hevc_dest = if is_demux_mode {
            Some(self.demux_target_path(op, track, "hevc"))
        } else {
            None
        };
        let workspace_dir = self.workspace.clone();
        let dest_hevc = |suffix: &str| -> PathBuf {
            demux_hevc_dest
                .clone()
                .unwrap_or_else(|| workspace_dir.join(format!("video_op{op_idx}_{suffix}.hevc")))
        };

        // In-RAM Streaming Pipe fast-path (no raw .hevc file written to scratch)
        match hdr_op {
            HdrProcessingOp::Advanced {
                dolby_vision,
                hdr10_plus,
            } => {
                return self.plan_advanced_hdr_pipeline(
                    op_idx,
                    op,
                    track,
                    dolby_vision,
                    hdr10_plus,
                    is_demux_mode,
                    duration_ms,
                    demux_hevc_dest,
                );
            }
            HdrProcessingOp::BakeDv7FelTo81 {
                backend,
                gpu_device_id,
                quality,
                preset,
                crop,
                use_vs_resizer,
            } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let vspipe_bin = self.tool(ToolKind::VsPipe)?;
                let felbaker_bin = self.tool(ToolKind::FelBaker)?;
                let ffms2_bin = self.tool(ToolKind::Ffms2)?;

                let bl_hevc = self.workspace.join(format!("fel_op{op_idx}_BL.hevc"));
                let el_hevc = self.workspace.join(format!("fel_op{op_idx}_EL.hevc"));
                let bl_part = ScratchManager::part_path_preserving_ext(&bl_hevc);
                let el_part = ScratchManager::part_path_preserving_ext(&el_hevc);

                let n_demux = format!("fel_demux_op{op_idx}");
                let (demux_producer, demux_input_arg, demux_deps) =
                    if let Some(producer) = self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)? {
                        (Some(producer), "-".to_string(), Vec::new())
                    } else {
                        let (raw_dep, raw_hevc) =
                            self.ensure_raw_extracted(op.source_input_index, op.source_track_index, None)?;
                        (None, raw_hevc.display().to_string(), raw_dep.into_iter().collect())
                    };

                self.nodes.push(ExecutableNode {
                    id: n_demux.clone(),
                    label: "Demux DV Profile 7 layers (BL.hevc + EL.hevc) for FEL baking".into(),
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin.clone(),
                    args: vec![
                        "demux".into(),
                        demux_input_arg,
                        "--bl-out".into(),
                        bl_part.display().to_string(),
                        "--el-out".into(),
                        el_part.display().to_string(),
                    ],
                    working_dir: Some(self.workspace.clone()),
                    pipe_producer: demux_producer,
                    depends_on: demux_deps,
                    expected_outputs: vec![bl_hevc.clone(), el_hevc.clone()],
                    atomic_commits: vec![
                        (bl_part, bl_hevc.clone()),
                        (el_part, el_hevc.clone()),
                    ],
                    duration_hint_ms: duration_ms,
                });

                let resolved_crop = match crop {
                    VideoCropMode::None => None,
                    VideoCropMode::Manual(c) if !c.is_zero() => Some(*c),
                    VideoCropMode::Manual(_) => None,
                    VideoCropMode::AutoCuda | VideoCropMode::AutoHw => self
                        .options
                        .detected_crops
                        .get(&(op.source_input_index, op.source_track_index))
                        .map(|r| r.crop)
                        .filter(|c| !c.is_zero()),
                };

                let rpu_81 = self.workspace.join(format!("fel_op{op_idx}_rpu81.bin"));
                let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_81);
                let mut rpu_args = Vec::new();
                if resolved_crop.is_some() {
                    rpu_args.push("-c".into());
                }
                rpu_args.extend([
                    "-m".into(),
                    "2".into(),
                    "extract-rpu".into(),
                    el_hevc.display().to_string(),
                    "-o".into(),
                    rpu_part.display().to_string(),
                ]);
                let n_rpu = format!("fel_extract_rpu_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_rpu.clone(),
                    label: "Extract and convert DV Profile 7 RPU -> 8.1 (dovi_tool)".into(),
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin.clone(),
                    args: rpu_args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: vec![n_demux.clone()],
                    expected_outputs: vec![rpu_81.clone()],
                    atomic_commits: vec![(rpu_part, rpu_81.clone())],
                    duration_hint_ms: duration_ms,
                });

                let vpy_path = self.workspace.join(format!("bake_fel_op{op_idx}.vpy"));
                let ffms2_lit = serde_json::to_string(&ffms2_bin.to_string_lossy().to_string())
                    .unwrap_or_else(|_| "\"ffms2.dll\"".into());
                let fel_lit = serde_json::to_string(&felbaker_bin.to_string_lossy().to_string())
                    .unwrap_or_else(|_| "\"felbaker.dll\"".into());
                let bl_lit = serde_json::to_string(&bl_hevc.to_string_lossy().to_string())
                    .unwrap_or_else(|_| "\"BL.hevc\"".into());
                let el_lit = serde_json::to_string(&el_hevc.to_string_lossy().to_string())
                    .unwrap_or_else(|_| "\"EL.hevc\"".into());

                let bake_block = if *use_vs_resizer {
                    "if el.width != bl.width or el.height != bl.height:\n\
                         el_up = core.resize.Bicubic(el, width=bl.width, height=bl.height, format=vs.YUV420P10)\n\
                     else:\n\
                         el_up = el\n\
                     baked_yuv = core.fel.Bake(bl, el_up, no_resample=1, dovi_metadata=0)\n\
                     baked_444 = core.resize.Bicubic(baked_yuv, format=vs.YUV444P12)\n\
                     baked_rgb = core.fel.ToRGB(baked_444)"
                } else {
                    "baked_rgb = core.fel.Bake(bl, el, no_resample=0, dovi_metadata=0)"
                };

                let crop_line = match resolved_crop {
                    Some(c) => format!(
                        "\nout = core.std.Crop(out, left={}, right={}, top={}, bottom={})",
                        c.left, c.right, c.top, c.bottom
                    ),
                    None => String::new(),
                };

                let vpy_content = format!(
                    "import vapoursynth as vs\n\
                     core = vs.core\n\
                     core.std.LoadPlugin({ffms2_lit})\n\
                     core.std.LoadPlugin({fel_lit})\n\
                     bl = core.ffms2.Source({bl_lit})\n\
                     el = core.ffms2.Source({el_lit})\n\
                     {bake_block}\n\
                     out = core.resize.Bilinear(\n\
                         baked_rgb,\n\
                         format=vs.YUV420P10,\n\
                         matrix_in_s=\"rgb\",\n\
                         transfer_in_s=\"st2084\",\n\
                         primaries_in_s=\"2020\",\n\
                         range_in_s=\"full\",\n\
                         matrix_s=\"2020ncl\",\n\
                         transfer_s=\"st2084\",\n\
                         primaries_s=\"2020\",\n\
                         range_s=\"limited\",\n\
                         dither_type=\"error_diffusion\",\n\
                     ){crop_line}\n\
                     out.set_output()\n"
                );

                self.prep_files.push(PreparedFile {
                    path: vpy_path.clone(),
                    content: vpy_content,
                });

                let vs_producer = PipeProducerSpec {
                    tool: ToolKind::VsPipe,
                    program: vspipe_bin,
                    args: vec![
                        "-c".into(),
                        "y4m".into(),
                        "--progress".into(),
                        vpy_path.display().to_string(),
                        "-".into(),
                    ],
                    working_dir: Some(self.workspace.clone()),
                };

                let out_hevc = dest_hevc("fel_baked_dv81");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let enc_preset = preset
                    .clone()
                    .unwrap_or_else(|| backend.default_preset().to_string());

                match backend {
                    FelBakeEncoderBackend::NvEncC
                    | FelBakeEncoderBackend::QsvEncC
                    | FelBakeEncoderBackend::VceEncC => {
                        let (enc_tool, enc_label) = match backend {
                            FelBakeEncoderBackend::NvEncC => (ToolKind::NvEncC, "NVEncC64"),
                            FelBakeEncoderBackend::QsvEncC => (ToolKind::QsvEncC, "QSVEncC64"),
                            FelBakeEncoderBackend::VceEncC => (ToolKind::VceEncC, "VCEEncC64"),
                            FelBakeEncoderBackend::X265 => unreachable!(),
                        };
                        let enc_bin = self.tool(enc_tool)?;
                        let mut enc_args = vec![
                            "--y4m".into(),
                            "-i".into(),
                            "-".into(),
                        ];
                        if let Some(dev_id) = gpu_device_id {
                            if !(matches!(backend, FelBakeEncoderBackend::QsvEncC) && *dev_id == 0) {
                                enc_args.extend(["-d".into(), dev_id.to_string()]);
                            }
                        }
                        enc_args.extend([
                            "-c".into(),
                            "hevc".into(),
                            "--output-depth".into(),
                            "10".into(),
                        ]);
                        let clamped_q = backend.quality_range().clamp(*quality);
                        match backend {
                            FelBakeEncoderBackend::NvEncC => {
                                enc_args.extend([
                                    "--preset".into(),
                                    enc_preset,
                                    "--qvbr".into(),
                                    format!("{clamped_q:.1}"),
                                ]);
                            }
                            FelBakeEncoderBackend::QsvEncC => {
                                enc_args.extend([
                                    "--quality".into(),
                                    enc_preset,
                                    "--icq".into(),
                                    format!("{}", clamped_q as u32),
                                ]);
                            }
                            FelBakeEncoderBackend::VceEncC => {
                                let q_int = clamped_q as u32;
                                enc_args.extend([
                                    "--preset".into(),
                                    enc_preset,
                                    "--cqp".into(),
                                    format!("{q_int}:{q_int}:{q_int}"),
                                ]);
                            }
                            FelBakeEncoderBackend::X265 => unreachable!(),
                        }
                        enc_args.extend([
                            "--colorprim".into(),
                            "bt2020".into(),
                            "--transfer".into(),
                            "smpte2084".into(),
                            "--colormatrix".into(),
                            "bt2020nc".into(),
                            "--colorrange".into(),
                            "limited".into(),
                            "--dolby-vision-profile".into(),
                            "8.1".into(),
                            "--dolby-vision-rpu".into(),
                            rpu_81.display().to_string(),
                            "--repeat-headers".into(),
                            "--aud".into(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ]);

                        let n_bake = format!("fel_bake_encode_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_bake.clone(),
                            label: format!(
                                "Bake DV7 FEL -> Profile 8.1 (vspipe + felbaker | {enc_label})"
                            ),
                            tool: enc_tool,
                            resource: NodeResource::Gpu,
                            program: enc_bin,
                            args: enc_args,
                            working_dir: Some(self.workspace.clone()),
                            pipe_producer: Some(vs_producer),
                            depends_on: vec![n_demux, n_rpu],
                            expected_outputs: vec![out_hevc.clone()],
                            atomic_commits: vec![(out_part, out_hevc.clone())],
                            duration_hint_ms: duration_ms,
                        });
                        return Ok((out_hevc, vec![n_bake], true));
                    }
                    FelBakeEncoderBackend::X265 => {
                        let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                        let baked_raw = self.workspace.join(format!("fel_op{op_idx}_x265_raw.hevc"));
                        let baked_raw_part = ScratchManager::part_path_preserving_ext(&baked_raw);
                        let n_enc = format!("fel_bake_x265_op{op_idx}");
                        let x265_args = vec![
                            "-hide_banner".into(),
                            "-loglevel".into(),
                            "warning".into(),
                            "-f".into(),
                            "yuv4mpegpipe".into(),
                            "-i".into(),
                            "-".into(),
                            "-c:v".into(),
                            "libx265".into(),
                            "-pix_fmt".into(),
                            "yuv420p10le".into(),
                            "-preset".into(),
                            enc_preset,
                            "-crf".into(),
                            format!("{:.1}", backend.quality_range().clamp(*quality)),
                            "-x265-params".into(),
                            "hdr10=1:repeat-headers=1:aud=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:range=limited".into(),
                            "-f".into(),
                            "hevc".into(),
                            "-y".into(),
                            baked_raw_part.display().to_string(),
                        ];
                        self.nodes.push(ExecutableNode {
                            id: n_enc.clone(),
                            label: "Bake DV7 FEL via VapourSynth + felbaker | libx265".into(),
                            tool: ToolKind::Ffmpeg,
                            resource: NodeResource::CpuIo,
                            program: ffmpeg_bin,
                            args: x265_args,
                            working_dir: Some(self.workspace.clone()),
                            pipe_producer: Some(vs_producer),
                            depends_on: vec![n_demux],
                            expected_outputs: vec![baked_raw.clone()],
                            atomic_commits: vec![(baked_raw_part, baked_raw.clone())],
                            duration_hint_ms: duration_ms,
                        });

                        let n_inj = format!("fel_inject_rpu_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_inj.clone(),
                            label: "Inject Profile 8.1 RPU into baked x265 HEVC (dovi_tool)".into(),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin,
                            args: vec![
                                "inject-rpu".into(),
                                "-i".into(),
                                baked_raw.display().to_string(),
                                "--rpu-in".into(),
                                rpu_81.display().to_string(),
                                "-o".into(),
                                out_part.display().to_string(),
                            ],
                            working_dir: Some(self.workspace.clone()),
                            pipe_producer: None,
                            depends_on: vec![n_enc, n_rpu],
                            expected_outputs: vec![out_hevc.clone()],
                            atomic_commits: vec![(out_part, out_hevc.clone())],
                            duration_hint_ms: duration_ms,
                        });
                        return Ok((out_hevc, vec![n_inj], true));
                    }
                }
            }
            HdrProcessingOp::ConvertDv7To81 {
                crop_rpu,
                explicit_crop,
            } => {
                let resolved_crop = explicit_crop.or_else(|| {
                    if *crop_rpu {
                        self.options
                            .detected_crops
                            .get(&(op.source_input_index, op.source_track_index))
                            .map(|r| r.crop)
                    } else {
                        None
                    }
                });
                if resolved_crop.filter(|c| !c.is_zero()).is_none() {
                    if let Some(producer) =
                        self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)?
                    {
                        let dovi_bin = self.tool(ToolKind::DoviTool)?;
                        let out_hevc = dest_hevc("dv81");
                        let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                        let mut args = Vec::new();
                        if *crop_rpu {
                            args.push("-c".into());
                        }
                        args.extend([
                            "-m".into(),
                            "2".into(),
                            "convert".into(),
                            "--discard".into(),
                            "-".into(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ]);
                        let n_conv = format!("dv7_to_81_pipe_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_conv.clone(),
                            label: "Streaming Pipe DV Profile 7 -> 8.1 (ffmpeg | dovi_tool)".into(),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin,
                            args,
                            working_dir: None,
                            pipe_producer: Some(producer),
                            depends_on: Vec::new(),
                            expected_outputs: vec![out_hevc.clone()],
                            atomic_commits: vec![(out_part, out_hevc.clone())],
                            duration_hint_ms: duration_ms,
                        });
                        return Ok((out_hevc, vec![n_conv], true));
                    }
                }
            }
            HdrProcessingOp::StripDolbyVisionToHdr10 => {
                if let Some(producer) =
                    self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)?
                {
                    let dovi_bin = self.tool(ToolKind::DoviTool)?;
                    let out_hevc = dest_hevc("hdr10_clean");
                    let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                    let n_id = format!("strip_dv_pipe_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_id.clone(),
                        label: "Streaming Pipe strip DV -> pure HDR10 (ffmpeg | dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args: vec![
                            "remove".into(),
                            "-".into(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ],
                        working_dir: None,
                        pipe_producer: Some(producer),
                        depends_on: Vec::new(),
                        expected_outputs: vec![out_hevc.clone()],
                        atomic_commits: vec![(out_part, out_hevc.clone())],
                        duration_hint_ms: duration_ms,
                    });
                    return Ok((out_hevc, vec![n_id], true));
                }
            }
            HdrProcessingOp::StripHdr10Plus => {
                if let Some(producer) =
                    self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)?
                {
                    let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                    let out_hevc = dest_hevc("no_hdr10plus");
                    let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                    let n_id = format!("strip_hdr10plus_pipe_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_id.clone(),
                        label: "Streaming Pipe strip HDR10+ (ffmpeg | hdr10plus_tool)".into(),
                        tool: ToolKind::Hdr10PlusTool,
                        resource: NodeResource::CpuIo,
                        program: hdr_bin,
                        args: vec![
                            "remove".into(),
                            "-".into(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ],
                        working_dir: None,
                        pipe_producer: Some(producer),
                        depends_on: Vec::new(),
                        expected_outputs: vec![out_hevc.clone()],
                        atomic_commits: vec![(out_part, out_hevc.clone())],
                        duration_hint_ms: duration_ms,
                    });
                    return Ok((out_hevc, vec![n_id], true));
                }
            }
            HdrProcessingOp::ExtractRpuOnly {
                convert_to_81,
                crop_rpu,
            } => {
                if let Some(producer) =
                    self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)?
                {
                    let dovi_bin = self.tool(ToolKind::DoviTool)?;
                    let out_rpu = if is_demux_mode {
                        self.demux_target_path(op, track, "rpu.bin")
                    } else {
                        self.workspace.join(format!("extracted_rpu_op{op_idx}.bin"))
                    };
                    let out_part = ScratchManager::part_path_preserving_ext(&out_rpu);
                    let mut args = Vec::new();
                    if *crop_rpu {
                        args.push("-c".into());
                    }
                    if *convert_to_81 {
                        args.extend(["-m".into(), "2".into()]);
                    }
                    args.extend([
                        "extract-rpu".into(),
                        "-".into(),
                        "-o".into(),
                        out_part.display().to_string(),
                    ]);
                    let n_ext = format!("extract_rpu_pipe_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_ext.clone(),
                        label: "Streaming Pipe extract RPU (.bin) (ffmpeg | dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args,
                        working_dir: None,
                        pipe_producer: Some(producer),
                        depends_on: Vec::new(),
                        expected_outputs: vec![out_rpu.clone()],
                        atomic_commits: vec![(out_part, out_rpu.clone())],
                        duration_hint_ms: duration_ms,
                    });
                    return Ok((out_rpu, vec![n_ext], false));
                }
            }
            _ => {}
        }

        // Standard disk-staged fallback (required for multi-step L5, HDR10+->DV, Inject, DemuxLayers, or --no-pipe)
        let (raw_dep, raw_hevc) =
            self.ensure_raw_extracted(op.source_input_index, op.source_track_index, None)?;
        let base_deps: Vec<String> = raw_dep.into_iter().collect();

        match hdr_op {
            HdrProcessingOp::ConvertDv7To81 {
                crop_rpu,
                explicit_crop,
            } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let resolved_crop = explicit_crop.or_else(|| {
                    if *crop_rpu {
                        self.options
                            .detected_crops
                            .get(&(op.source_input_index, op.source_track_index))
                            .map(|r| r.crop)
                    } else {
                        None
                    }
                });

                let out_hevc = dest_hevc("dv81");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);

                if let Some(crop_box) = resolved_crop.filter(|c| !c.is_zero()) {
                    // Exact pipeline with custom L5 active area settings:
                    // extract-rpu (-m 2) -> editor (L5 JSON) -> remove (BL) -> inject-rpu
                    let rpu_raw = self.workspace.join(format!("rpu_op{op_idx}_81.bin"));
                    let rpu_raw_part = ScratchManager::part_path_preserving_ext(&rpu_raw);
                    let n_ext = format!("dv_extract_rpu_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_ext.clone(),
                        label: "Extract RPU converted to Profile 8.1 (dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin.clone(),
                        args: vec![
                            "-m".into(),
                            "2".into(),
                            "extract-rpu".into(),
                            raw_hevc.display().to_string(),
                            "-o".into(),
                            rpu_raw_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: base_deps.clone(),
                        expected_outputs: vec![rpu_raw.clone()],
                        atomic_commits: vec![(rpu_raw_part, rpu_raw.clone())],
                        duration_hint_ms: duration_ms,
                    });

                    let edit_cfg_path = self.workspace.join(format!("dovi_l5_op{op_idx}.json"));
                    self.prep_files.push(PreparedFile {
                        path: edit_cfg_path.clone(),
                        content: build_dovi_l5_editor_json(crop_box),
                    });

                    let rpu_edited = self.workspace.join(format!("rpu_op{op_idx}_l5.bin"));
                    let rpu_edited_part = ScratchManager::part_path_preserving_ext(&rpu_edited);
                    let n_edit = format!("dv_edit_l5_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_edit.clone(),
                        label: format!(
                            "Apply L5 active area borders (T:{} B:{} L:{} R:{}) to RPU",
                            crop_box.top, crop_box.bottom, crop_box.left, crop_box.right
                        ),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin.clone(),
                        args: vec![
                            "editor".into(),
                            "-i".into(),
                            rpu_raw.display().to_string(),
                            "-j".into(),
                            edit_cfg_path.display().to_string(),
                            "-o".into(),
                            rpu_edited_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: vec![n_ext],
                        expected_outputs: vec![rpu_edited.clone()],
                        atomic_commits: vec![(rpu_edited_part, rpu_edited.clone())],
                        duration_hint_ms: None,
                    });

                    let bl_clean = self.workspace.join(format!("bl_op{op_idx}.hevc"));
                    let bl_part = ScratchManager::part_path_preserving_ext(&bl_clean);
                    let n_rm = format!("dv_strip_bl_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_rm.clone(),
                        label: "Clean HEVC Base Layer (strip original EL/RPU)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin.clone(),
                        args: vec![
                            "remove".into(),
                            raw_hevc.display().to_string(),
                            "-o".into(),
                            bl_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: base_deps,
                        expected_outputs: vec![bl_clean.clone()],
                        atomic_commits: vec![(bl_part, bl_clean.clone())],
                        duration_hint_ms: duration_ms,
                    });

                    let n_inj = format!("dv_inject_81_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_inj.clone(),
                        label: "Inject Profile 8.1 RPU with L5 into Base Layer (dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args: vec![
                            "inject-rpu".into(),
                            "-i".into(),
                            bl_clean.display().to_string(),
                            "--rpu-in".into(),
                            rpu_edited.display().to_string(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: vec![n_edit, n_rm],
                        expected_outputs: vec![out_hevc.clone()],
                        atomic_commits: vec![(out_part, out_hevc.clone())],
                        duration_hint_ms: duration_ms,
                    });

                    Ok((out_hevc, vec![n_inj], true))
                } else {
                    // Single-pass fast-path: `dovi_tool [-c] -m 2 convert --discard`
                    let mut args = Vec::new();
                    if *crop_rpu {
                        args.push("-c".into());
                    }
                    args.extend([
                        "-m".into(),
                        "2".into(),
                        "convert".into(),
                        "--discard".into(),
                        raw_hevc.display().to_string(),
                        "-o".into(),
                        out_part.display().to_string(),
                    ]);

                    let n_conv = format!("dv7_to_81_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_conv.clone(),
                        label: "Convert Dolby Vision Profile 7 -> 8.1 (dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args,
                        working_dir: None,
                pipe_producer: None,
                        depends_on: base_deps,
                        expected_outputs: vec![out_hevc.clone()],
                        atomic_commits: vec![(out_part, out_hevc.clone())],
                        duration_hint_ms: duration_ms,
                    });
                    Ok((out_hevc, vec![n_conv], true))
                }
            }

            HdrProcessingOp::StripDolbyVisionToHdr10 => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let out_hevc = dest_hevc("hdr10_clean");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let n_id = format!("strip_dv_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_id.clone(),
                    label: "Strip Dolby Vision -> pure HDR10 (dovi_tool)".into(),
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args: vec![
                        "remove".into(),
                        raw_hevc.display().to_string(),
                        "-o".into(),
                        out_part.display().to_string(),
                    ],
                    working_dir: None,
                pipe_producer: None,
                    depends_on: base_deps,
                    expected_outputs: vec![out_hevc.clone()],
                    atomic_commits: vec![(out_part, out_hevc.clone())],
                    duration_hint_ms: duration_ms,
                });
                Ok((out_hevc, vec![n_id], true))
            }

            HdrProcessingOp::StripHdr10Plus => {
                let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                let out_hevc = dest_hevc("no_hdr10plus");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let n_id = format!("strip_hdr10plus_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_id.clone(),
                    label: "Strip HDR10+ dynamic metadata (hdr10plus_tool)".into(),
                    tool: ToolKind::Hdr10PlusTool,
                    resource: NodeResource::CpuIo,
                    program: hdr_bin,
                    args: vec![
                        "remove".into(),
                        raw_hevc.display().to_string(),
                        "-o".into(),
                        out_part.display().to_string(),
                    ],
                    working_dir: None,
                pipe_producer: None,
                    depends_on: base_deps,
                    expected_outputs: vec![out_hevc.clone()],
                    atomic_commits: vec![(out_part, out_hevc.clone())],
                    duration_hint_ms: duration_ms,
                });
                Ok((out_hevc, vec![n_id], true))
            }

            HdrProcessingOp::ConvertHdr10PlusToDv81 => {
                let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                let dovi_bin = self.tool(ToolKind::DoviTool)?;

                let json_out = self.workspace.join(format!("hdr10plus_op{op_idx}.json"));
                let json_part = ScratchManager::part_path_preserving_ext(&json_out);
                let n_ext = format!("extract_hdr10plus_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_ext.clone(),
                    label: "Extract HDR10+ dynamic metadata (hdr10plus_tool)".into(),
                    tool: ToolKind::Hdr10PlusTool,
                    resource: NodeResource::CpuIo,
                    program: hdr_bin,
                    args: vec![
                        "extract".into(),
                        raw_hevc.display().to_string(),
                        "-o".into(),
                        json_part.display().to_string(),
                    ],
                    working_dir: None,
                pipe_producer: None,
                    depends_on: base_deps.clone(),
                    expected_outputs: vec![json_out.clone()],
                    atomic_commits: vec![(json_part, json_out.clone())],
                    duration_hint_ms: duration_ms,
                });

                let (max_cll, max_fall) = match &track.details {
                    TrackDetails::Video(v) => (v.hdr.max_cll, v.hdr.max_fall),
                    _ => (None, None),
                };
                let gen_cfg_path = self.workspace.join(format!("dovi_gen_op{op_idx}.json"));
                self.prep_files.push(PreparedFile {
                    path: gen_cfg_path.clone(),
                    content: build_dovi_generate_json(max_cll, max_fall),
                });

                let rpu_out = self.workspace.join(format!("generated_rpu_op{op_idx}.bin"));
                let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_out);
                let n_gen = format!("generate_rpu_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_gen.clone(),
                    label: "Generate DV Profile 8.1 RPU from HDR10+ (dovi_tool)".into(),
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin.clone(),
                    args: vec![
                        "generate".into(),
                        "-j".into(),
                        gen_cfg_path.display().to_string(),
                        "--hdr10plus-json".into(),
                        json_out.display().to_string(),
                        "-o".into(),
                        rpu_part.display().to_string(),
                    ],
                    working_dir: None,
                pipe_producer: None,
                    depends_on: vec![n_ext],
                    expected_outputs: vec![rpu_out.clone()],
                    atomic_commits: vec![(rpu_part, rpu_out.clone())],
                    duration_hint_ms: None,
                });

                let out_hevc = dest_hevc("hdr10plus_to_dv81");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let n_inj = format!("inject_gen_rpu_op{op_idx}");
                let mut inj_deps = base_deps;
                inj_deps.push(n_gen);

                self.nodes.push(ExecutableNode {
                    id: n_inj.clone(),
                    label: "Inject Profile 8.1 RPU into HEVC stream (dovi_tool)".into(),
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args: vec![
                        "inject-rpu".into(),
                        "-i".into(),
                        raw_hevc.display().to_string(),
                        "--rpu-in".into(),
                        rpu_out.display().to_string(),
                        "-o".into(),
                        out_part.display().to_string(),
                    ],
                    working_dir: None,
                pipe_producer: None,
                    depends_on: inj_deps,
                    expected_outputs: vec![out_hevc.clone()],
                    atomic_commits: vec![(out_part, out_hevc.clone())],
                    duration_hint_ms: duration_ms,
                });

                Ok((out_hevc, vec![n_inj], true))
            }

            HdrProcessingOp::InjectRpu {
                rpu_input_index,
                crop_rpu,
                explicit_crop,
            } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let rpu_src = self
                    .graphs
                    .get(*rpu_input_index)
                    .ok_or(PlanError::InvalidInputIndex(*rpu_input_index))?
                    .path
                    .clone();

                let mut deps = base_deps;
                let mut rpu_to_inject = rpu_src;
                let mut pass_crop_flag = *crop_rpu;

                let resolved_crop = explicit_crop.or_else(|| {
                    if *crop_rpu {
                        self.options
                            .detected_crops
                            .get(&(op.source_input_index, op.source_track_index))
                            .map(|r| r.crop)
                    } else {
                        None
                    }
                });

                if let Some(crop_box) = resolved_crop.filter(|c| !c.is_zero()) {
                    let edit_cfg_path = self.workspace.join(format!("dovi_inj_l5_op{op_idx}.json"));
                    self.prep_files.push(PreparedFile {
                        path: edit_cfg_path.clone(),
                        content: build_dovi_l5_editor_json(crop_box),
                    });
                    let rpu_edited = self.workspace.join(format!("rpu_inj_op{op_idx}_l5.bin"));
                    let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_edited);
                    let n_edit = format!("edit_rpu_inj_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_edit.clone(),
                        label: "Update L5 active area on external RPU (dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin.clone(),
                        args: vec![
                            "editor".into(),
                            "-i".into(),
                            rpu_to_inject.display().to_string(),
                            "-j".into(),
                            edit_cfg_path.display().to_string(),
                            "-o".into(),
                            rpu_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: Vec::new(),
                        expected_outputs: vec![rpu_edited.clone()],
                        atomic_commits: vec![(rpu_part, rpu_edited.clone())],
                        duration_hint_ms: None,
                    });
                    deps.push(n_edit);
                    rpu_to_inject = rpu_edited;
                    pass_crop_flag = false;
                }

                let out_hevc = dest_hevc("rpu_injected");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let mut args = Vec::new();
                if pass_crop_flag {
                    args.push("-c".into());
                }
                args.extend([
                    "inject-rpu".into(),
                    "-i".into(),
                    raw_hevc.display().to_string(),
                    "--rpu-in".into(),
                    rpu_to_inject.display().to_string(),
                    "-o".into(),
                    out_part.display().to_string(),
                ]);

                let n_inj = format!("inject_rpu_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_inj.clone(),
                    label: "Inject external RPU into HEVC stream (dovi_tool)".into(),
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args,
                    working_dir: None,
                pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_hevc.clone()],
                    atomic_commits: vec![(out_part, out_hevc.clone())],
                    duration_hint_ms: duration_ms,
                });

                Ok((out_hevc, vec![n_inj], true))
            }

            HdrProcessingOp::InjectHdr10Plus { json_input_index } => {
                let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                let json_src = self
                    .graphs
                    .get(*json_input_index)
                    .ok_or(PlanError::InvalidInputIndex(*json_input_index))?
                    .path
                    .clone();

                let out_hevc = dest_hevc("hdr10plus_injected");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let n_inj = format!("inject_hdr10plus_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_inj.clone(),
                    label: "Inject external HDR10+ JSON into HEVC stream (hdr10plus_tool)".into(),
                    tool: ToolKind::Hdr10PlusTool,
                    resource: NodeResource::CpuIo,
                    program: hdr_bin,
                    args: vec![
                        "inject".into(),
                        "-i".into(),
                        raw_hevc.display().to_string(),
                        "-j".into(),
                        json_src.display().to_string(),
                        "-o".into(),
                        out_part.display().to_string(),
                    ],
                    working_dir: None,
                pipe_producer: None,
                    depends_on: base_deps,
                    expected_outputs: vec![out_hevc.clone()],
                    atomic_commits: vec![(out_part, out_hevc.clone())],
                    duration_hint_ms: duration_ms,
                });

                Ok((out_hevc, vec![n_inj], true))
            }

            HdrProcessingOp::ExtractRpuOnly {
                convert_to_81,
                crop_rpu,
            } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let out_rpu = if is_demux_mode {
                    self.demux_target_path(op, track, "rpu.bin")
                } else {
                    self.workspace.join(format!("extracted_rpu_op{op_idx}.bin"))
                };
                let out_part = ScratchManager::part_path_preserving_ext(&out_rpu);

                let mut args = Vec::new();
                if *crop_rpu {
                    args.push("-c".into());
                }
                if *convert_to_81 {
                    args.extend(["-m".into(), "2".into()]);
                }
                args.extend([
                    "extract-rpu".into(),
                    raw_hevc.display().to_string(),
                    "-o".into(),
                    out_part.display().to_string(),
                ]);

                let n_ext = format!("extract_rpu_only_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_ext.clone(),
                    label: "Extract Dolby Vision RPU (.bin) via dovi_tool".into(),
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args,
                    working_dir: None,
                pipe_producer: None,
                    depends_on: base_deps,
                    expected_outputs: vec![out_rpu.clone()],
                    atomic_commits: vec![(out_part, out_rpu.clone())],
                    duration_hint_ms: duration_ms,
                });

                Ok((out_rpu, vec![n_ext], false))
            }

            HdrProcessingOp::DemuxDvLayers { include_el } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let out_dir = match &self.spec.output {
                    JobOutputMode::Demux { output_dir, .. } => output_dir.clone(),
                    _ => self.workspace.clone(),
                };
                let prefix = self.demux_prefix();
                let raw_bl = out_dir.join(format!("{prefix}_BL.hevc"));
                let bl_out = if is_demux_mode {
                    self.claim_demux_file(raw_bl)
                } else {
                    raw_bl
                };
                let bl_part = ScratchManager::part_path_preserving_ext(&bl_out);

                if *include_el {
                    let raw_el = out_dir.join(format!("{prefix}_EL.hevc"));
                    let el_out = if is_demux_mode {
                        self.claim_demux_file(raw_el)
                    } else {
                        raw_el
                    };
                    let el_part = ScratchManager::part_path_preserving_ext(&el_out);
                    let n_demux = format!("demux_dv_layers_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_demux.clone(),
                        label: "Demux separate Base Layer + Enhancement Layer (dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args: vec![
                            "demux".into(),
                            raw_hevc.display().to_string(),
                            "--bl-out".into(),
                            bl_part.display().to_string(),
                            "--el-out".into(),
                            el_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: base_deps,
                        expected_outputs: vec![bl_out.clone(), el_out.clone()],
                        atomic_commits: vec![(bl_part, bl_out.clone()), (el_part, el_out)],
                        duration_hint_ms: duration_ms,
                    });
                    Ok((bl_out, vec![n_demux], !is_demux_mode))
                } else {
                    let raw_rpu = out_dir.join(format!("{prefix}_RPU.bin"));
                    let rpu_out = if is_demux_mode {
                        self.claim_demux_file(raw_rpu)
                    } else {
                        raw_rpu
                    };
                    let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_out);
                    let n_bl = format!("demux_dv_bl_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_bl.clone(),
                        label: "Extract HDR10 Base Layer (dovi_tool remove)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin.clone(),
                        args: vec![
                            "remove".into(),
                            raw_hevc.display().to_string(),
                            "-o".into(),
                            bl_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: base_deps.clone(),
                        expected_outputs: vec![bl_out.clone()],
                        atomic_commits: vec![(bl_part, bl_out.clone())],
                        duration_hint_ms: duration_ms,
                    });
                    let n_rpu = format!("demux_dv_rpu_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_rpu.clone(),
                        label: "Extract Dolby Vision RPU (.bin)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args: vec![
                            "extract-rpu".into(),
                            raw_hevc.display().to_string(),
                            "-o".into(),
                            rpu_part.display().to_string(),
                        ],
                        working_dir: None,
                pipe_producer: None,
                        depends_on: base_deps,
                        expected_outputs: vec![rpu_out.clone()],
                        atomic_commits: vec![(rpu_part, rpu_out)],
                        duration_hint_ms: duration_ms,
                    });
                    Ok((bl_out, vec![n_bl, n_rpu], !is_demux_mode))
                }
            }
            HdrProcessingOp::BakeDv7FelTo81 { .. } => {
                unreachable!("BakeDv7FelTo81 is always planned before ensure_raw_extracted")
            }
            HdrProcessingOp::Advanced { .. } => {
                unreachable!("Advanced is always planned before ensure_raw_extracted")
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_advanced_hdr_pipeline(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        track: &Track,
        dolby_vision: &DvProcessingMode,
        hdr10_plus: &Hdr10PlusProcessingMode,
        is_demux_mode: bool,
        duration_ms: Option<u64>,
        demux_hevc_dest: Option<PathBuf>,
    ) -> Result<(PathBuf, Vec<String>, bool), PlanError> {
        let workspace_dir = self.workspace.clone();
        let final_dest = |suffix: &str| -> PathBuf {
            demux_hevc_dest
                .clone()
                .unwrap_or_else(|| workspace_dir.join(format!("video_op{op_idx}_{suffix}.hevc")))
        };

        // Case 1: HDR10+ -> DV 8.1 (standalone, DV must be Keep)
        if let Hdr10PlusProcessingMode::ConvertToDv81 {
            peak_source,
            drop_hdr10_plus_after,
        } = hdr10_plus
        {
            let (raw_dep, raw_hevc) =
                self.ensure_raw_extracted(op.source_input_index, op.source_track_index, None)?;
            let base_deps: Vec<String> = raw_dep.into_iter().collect();

            let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
            let dovi_bin = self.tool(ToolKind::DoviTool)?;

            let json_out = self.workspace.join(format!("hdr10plus_op{op_idx}.json"));
            let json_part = ScratchManager::part_path_preserving_ext(&json_out);
            let n_ext = format!("extract_hdr10plus_op{op_idx}");
            self.nodes.push(ExecutableNode {
                id: n_ext.clone(),
                label: "Extract HDR10+ dynamic metadata (hdr10plus_tool)".into(),
                tool: ToolKind::Hdr10PlusTool,
                resource: NodeResource::CpuIo,
                program: hdr_bin,
                args: vec![
                    "extract".into(),
                    raw_hevc.display().to_string(),
                    "-o".into(),
                    json_part.display().to_string(),
                ],
                working_dir: None,
                pipe_producer: None,
                depends_on: base_deps.clone(),
                expected_outputs: vec![json_out.clone()],
                atomic_commits: vec![(json_part, json_out.clone())],
                duration_hint_ms: duration_ms,
            });

            let (max_cll, max_fall) = match &track.details {
                TrackDetails::Video(v) => (v.hdr.max_cll, v.hdr.max_fall),
                _ => (None, None),
            };
            let gen_cfg_path = self.workspace.join(format!("dovi_gen_op{op_idx}.json"));
            self.prep_files.push(PreparedFile {
                path: gen_cfg_path.clone(),
                content: build_dovi_generate_json(max_cll, max_fall),
            });

            let rpu_out = self.workspace.join(format!("generated_rpu_op{op_idx}.bin"));
            let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_out);
            let n_gen = format!("generate_rpu_op{op_idx}");
            self.nodes.push(ExecutableNode {
                id: n_gen.clone(),
                label: format!(
                    "Generate DV Profile 8.1 RPU from HDR10+ (peak: {})",
                    peak_source.cli_arg()
                ),
                tool: ToolKind::DoviTool,
                resource: NodeResource::CpuIo,
                program: dovi_bin.clone(),
                args: vec![
                    "generate".into(),
                    "-j".into(),
                    gen_cfg_path.display().to_string(),
                    "--hdr10plus-json".into(),
                    json_out.display().to_string(),
                    "--hdr10plus-peak-source".into(),
                    peak_source.cli_arg().into(),
                    "-o".into(),
                    rpu_part.display().to_string(),
                ],
                working_dir: None,
                pipe_producer: None,
                depends_on: vec![n_ext],
                expected_outputs: vec![rpu_out.clone()],
                atomic_commits: vec![(rpu_part, rpu_out.clone())],
                duration_hint_ms: None,
            });

            let out_hevc = final_dest("hdr10plus_to_dv81");
            let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
            let n_inj = format!("inject_gen_rpu_op{op_idx}");
            let mut inj_deps = base_deps;
            inj_deps.push(n_gen);

            let mut inj_args = Vec::new();
            if *drop_hdr10_plus_after {
                inj_args.push("--drop-hdr10plus".into());
            }
            inj_args.extend([
                "inject-rpu".into(),
                "-i".into(),
                raw_hevc.display().to_string(),
                "--rpu-in".into(),
                rpu_out.display().to_string(),
                "-o".into(),
                out_part.display().to_string(),
            ]);

            self.nodes.push(ExecutableNode {
                id: n_inj.clone(),
                label: if *drop_hdr10_plus_after {
                    "Inject Profile 8.1 RPU and drop HDR10+ (dovi_tool)".into()
                } else {
                    "Inject Profile 8.1 RPU into HEVC stream (dovi_tool)".into()
                },
                tool: ToolKind::DoviTool,
                resource: NodeResource::CpuIo,
                program: dovi_bin,
                args: inj_args,
                working_dir: None,
                pipe_producer: None,
                depends_on: inj_deps,
                expected_outputs: vec![out_hevc.clone()],
                atomic_commits: vec![(out_part, out_hevc.clone())],
                duration_hint_ms: duration_ms,
            });

            return Ok((out_hevc, vec![n_inj], true));
        }

        // Case 2: DV = Keep, HDR10+ = Strip
        if matches!(dolby_vision, DvProcessingMode::Keep)
            && matches!(hdr10_plus, Hdr10PlusProcessingMode::Strip)
        {
            return self.plan_hdr_pipeline(
                op_idx,
                op,
                track,
                &HdrProcessingOp::StripHdr10Plus,
                is_demux_mode,
                duration_ms,
            );
        }

        // Case 3: DV = Keep, HDR10+ = InjectJson
        if let (DvProcessingMode::Keep, Hdr10PlusProcessingMode::InjectJson { json_input_index }) =
            (dolby_vision, hdr10_plus)
        {
            return self.plan_hdr_pipeline(
                op_idx,
                op,
                track,
                &HdrProcessingOp::InjectHdr10Plus {
                    json_input_index: *json_input_index,
                },
                is_demux_mode,
                duration_ms,
            );
        }

        // Case 4: Active DV op paired with HDR10+ Keep / Strip / InjectJson
        let drop_h10p = matches!(hdr10_plus, Hdr10PlusProcessingMode::Strip);
        let chain_inject_json = match hdr10_plus {
            Hdr10PlusProcessingMode::InjectJson { json_input_index } => Some(*json_input_index),
            _ => None,
        };

        let stage1_dest = |suffix: &str| -> PathBuf {
            if chain_inject_json.is_some() {
                workspace_dir.join(format!("video_op{op_idx}_dv_stage.hevc"))
            } else {
                final_dest(suffix)
            }
        };

        let (stage1_hevc, stage1_deps) = match dolby_vision {
            DvProcessingMode::Keep => unreachable!("Handled in Cases 1-3"),

            DvProcessingMode::Strip => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let out_hevc = stage1_dest(if drop_h10p {
                    "hdr10_static"
                } else {
                    "hdr10_clean"
                });
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let mut args = Vec::new();
                if drop_h10p {
                    args.push("--drop-hdr10plus".into());
                }
                args.push("remove".into());

                if let Some(producer) =
                    self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)?
                {
                    args.extend(["-".into(), "-o".into(), out_part.display().to_string()]);
                    let n_id = format!("strip_dv_pipe_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_id.clone(),
                        label: if drop_h10p {
                            "Streaming Pipe strip DV + HDR10+ -> static HDR10 (ffmpeg | dovi_tool)".into()
                        } else {
                            "Streaming Pipe strip DV -> pure HDR10 (ffmpeg | dovi_tool)".into()
                        },
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args,
                        working_dir: None,
                        pipe_producer: Some(producer),
                        depends_on: Vec::new(),
                        expected_outputs: vec![out_hevc.clone()],
                        atomic_commits: vec![(out_part, out_hevc.clone())],
                        duration_hint_ms: duration_ms,
                    });
                    (out_hevc, vec![n_id])
                } else {
                    let (raw_dep, raw_hevc) = self.ensure_raw_extracted(
                        op.source_input_index,
                        op.source_track_index,
                        None,
                    )?;
                    args.extend([
                        raw_hevc.display().to_string(),
                        "-o".into(),
                        out_part.display().to_string(),
                    ]);
                    let n_id = format!("strip_dv_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_id.clone(),
                        label: if drop_h10p {
                            "Strip Dolby Vision + HDR10+ -> static HDR10 (dovi_tool)".into()
                        } else {
                            "Strip Dolby Vision -> pure HDR10 (dovi_tool)".into()
                        },
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args,
                        working_dir: None,
                        pipe_producer: None,
                        depends_on: raw_dep.into_iter().collect(),
                        expected_outputs: vec![out_hevc.clone()],
                        atomic_commits: vec![(out_part, out_hevc.clone())],
                        duration_hint_ms: duration_ms,
                    });
                    (out_hevc, vec![n_id])
                }
            }

            DvProcessingMode::ConvertProfile {
                target_profile,
                crop_rpu,
                explicit_crop,
            } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let resolved_crop = explicit_crop.or_else(|| {
                    if *crop_rpu {
                        self.options
                            .detected_crops
                            .get(&(op.source_input_index, op.source_track_index))
                            .map(|r| r.crop)
                    } else {
                        None
                    }
                });
                let suffix = match target_profile {
                    DvConvertTargetProfile::Profile81Lossless => "dv81",
                    DvConvertTargetProfile::Profile81PreserveMapping => "dv81_map",
                    DvConvertTargetProfile::Profile7Mel => "dv7_mel",
                    DvConvertTargetProfile::Profile84Hlg => "dv84",
                };
                let out_hevc = stage1_dest(suffix);
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let mode_arg = target_profile.dovi_mode_arg();
                let discard_el = target_profile.discard_el();

                if let Some(crop_box) = resolved_crop.filter(|c| !c.is_zero()) {
                    let (raw_dep, raw_hevc) = self.ensure_raw_extracted(
                        op.source_input_index,
                        op.source_track_index,
                        None,
                    )?;
                    let base_deps: Vec<String> = raw_dep.into_iter().collect();
                    let edit_cfg_path = self.workspace.join(format!("dovi_l5_op{op_idx}.json"));
                    self.prep_files.push(PreparedFile {
                        path: edit_cfg_path.clone(),
                        content: build_dovi_l5_editor_json(crop_box),
                    });

                    if discard_el {
                        let rpu_raw = self.workspace.join(format!("rpu_op{op_idx}_conv.bin"));
                        let rpu_raw_part = ScratchManager::part_path_preserving_ext(&rpu_raw);
                        let n_ext = format!("dv_extract_rpu_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_ext.clone(),
                            label: format!(
                                "Extract RPU converted with mode {mode_arg} (dovi_tool)"
                            ),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin.clone(),
                            args: vec![
                                "-m".into(),
                                mode_arg.into(),
                                "extract-rpu".into(),
                                raw_hevc.display().to_string(),
                                "-o".into(),
                                rpu_raw_part.display().to_string(),
                            ],
                            working_dir: None,
                            pipe_producer: None,
                            depends_on: base_deps.clone(),
                            expected_outputs: vec![rpu_raw.clone()],
                            atomic_commits: vec![(rpu_raw_part, rpu_raw.clone())],
                            duration_hint_ms: duration_ms,
                        });

                        let rpu_edited = self.workspace.join(format!("rpu_op{op_idx}_l5.bin"));
                        let rpu_edited_part = ScratchManager::part_path_preserving_ext(&rpu_edited);
                        let n_edit = format!("dv_edit_l5_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_edit.clone(),
                            label: format!(
                                "Apply L5 active area borders (T:{} B:{} L:{} R:{}) to RPU",
                                crop_box.top, crop_box.bottom, crop_box.left, crop_box.right
                            ),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin.clone(),
                            args: vec![
                                "editor".into(),
                                "-i".into(),
                                rpu_raw.display().to_string(),
                                "-j".into(),
                                edit_cfg_path.display().to_string(),
                                "-o".into(),
                                rpu_edited_part.display().to_string(),
                            ],
                            working_dir: None,
                            pipe_producer: None,
                            depends_on: vec![n_ext],
                            expected_outputs: vec![rpu_edited.clone()],
                            atomic_commits: vec![(rpu_edited_part, rpu_edited.clone())],
                            duration_hint_ms: None,
                        });

                        let bl_clean = self.workspace.join(format!("bl_op{op_idx}.hevc"));
                        let bl_part = ScratchManager::part_path_preserving_ext(&bl_clean);
                        let n_rm = format!("dv_strip_bl_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_rm.clone(),
                            label: "Clean HEVC Base Layer (strip original EL/RPU)".into(),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin.clone(),
                            args: vec![
                                "remove".into(),
                                raw_hevc.display().to_string(),
                                "-o".into(),
                                bl_part.display().to_string(),
                            ],
                            working_dir: None,
                            pipe_producer: None,
                            depends_on: base_deps,
                            expected_outputs: vec![bl_clean.clone()],
                            atomic_commits: vec![(bl_part, bl_clean.clone())],
                            duration_hint_ms: duration_ms,
                        });

                        let mut inj_args = Vec::new();
                        if drop_h10p {
                            inj_args.push("--drop-hdr10plus".into());
                        }
                        inj_args.extend([
                            "inject-rpu".into(),
                            "-i".into(),
                            bl_clean.display().to_string(),
                            "--rpu-in".into(),
                            rpu_edited.display().to_string(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ]);
                        let n_inj = format!("dv_inject_conv_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_inj.clone(),
                            label: if drop_h10p {
                                "Inject converted RPU with L5 and drop HDR10+ (dovi_tool)".into()
                            } else {
                                "Inject converted RPU with L5 into Base Layer (dovi_tool)".into()
                            },
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin,
                            args: inj_args,
                            working_dir: None,
                            pipe_producer: None,
                            depends_on: vec![n_edit, n_rm],
                            expected_outputs: vec![out_hevc.clone()],
                            atomic_commits: vec![(out_part, out_hevc.clone())],
                            duration_hint_ms: duration_ms,
                        });
                        (out_hevc, vec![n_inj])
                    } else {
                        // Profile 7 MEL: convert in place preserving EL while applying L5 edit config
                        let mut args = Vec::new();
                        if drop_h10p {
                            args.push("--drop-hdr10plus".into());
                        }
                        args.extend([
                            "--edit-config".into(),
                            edit_cfg_path.display().to_string(),
                            "-m".into(),
                            mode_arg.into(),
                            "convert".into(),
                            raw_hevc.display().to_string(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ]);
                        let n_conv = format!("dv_convert_l5_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_conv.clone(),
                            label: "Convert DV to Profile 7 MEL with L5 edit (dovi_tool)".into(),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin,
                            args,
                            working_dir: None,
                            pipe_producer: None,
                            depends_on: base_deps,
                            expected_outputs: vec![out_hevc.clone()],
                            atomic_commits: vec![(out_part, out_hevc.clone())],
                            duration_hint_ms: duration_ms,
                        });
                        (out_hevc, vec![n_conv])
                    }
                } else {
                    let mut args = Vec::new();
                    if drop_h10p {
                        args.push("--drop-hdr10plus".into());
                    }
                    if *crop_rpu {
                        args.push("-c".into());
                    }
                    args.extend(["-m".into(), mode_arg.into(), "convert".into()]);
                    if discard_el {
                        args.push("--discard".into());
                    }

                    if let Some(producer) =
                        self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)?
                    {
                        args.extend(["-".into(), "-o".into(), out_part.display().to_string()]);
                        let n_conv = format!("dv_convert_pipe_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_conv.clone(),
                            label: format!(
                                "Streaming Pipe DV convert (mode {mode_arg}{}) (ffmpeg | dovi_tool)",
                                if drop_h10p { " + drop HDR10+" } else { "" }
                            ),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin,
                            args,
                            working_dir: None,
                            pipe_producer: Some(producer),
                            depends_on: Vec::new(),
                            expected_outputs: vec![out_hevc.clone()],
                            atomic_commits: vec![(out_part, out_hevc.clone())],
                            duration_hint_ms: duration_ms,
                        });
                        (out_hevc, vec![n_conv])
                    } else {
                        let (raw_dep, raw_hevc) = self.ensure_raw_extracted(
                            op.source_input_index,
                            op.source_track_index,
                            None,
                        )?;
                        args.extend([
                            raw_hevc.display().to_string(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ]);
                        let n_conv = format!("dv_convert_op{op_idx}");
                        self.nodes.push(ExecutableNode {
                            id: n_conv.clone(),
                            label: format!(
                                "Convert DV (mode {mode_arg}{}) (dovi_tool)",
                                if drop_h10p { " + drop HDR10+" } else { "" }
                            ),
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin,
                            args,
                            working_dir: None,
                            pipe_producer: None,
                            depends_on: raw_dep.into_iter().collect(),
                            expected_outputs: vec![out_hevc.clone()],
                            atomic_commits: vec![(out_part, out_hevc.clone())],
                            duration_hint_ms: duration_ms,
                        });
                        (out_hevc, vec![n_conv])
                    }
                }
            }

            DvProcessingMode::BakeDv7FelTo81 {
                backend,
                gpu_device_id,
                quality,
                preset,
                crop,
                use_vs_resizer,
            } => {
                // Reuse the exact VapourSynth + felbaker pipeline; baking produces a clean re-encode
                // without source HDR10+ SEI so strip HDR10+ requires no extra pass.
                let legacy = HdrProcessingOp::BakeDv7FelTo81 {
                    backend: *backend,
                    gpu_device_id: *gpu_device_id,
                    quality: *quality,
                    preset: preset.clone(),
                    crop: *crop,
                    use_vs_resizer: *use_vs_resizer,
                };
                let (p, deps, _) = self.plan_hdr_pipeline(
                    op_idx,
                    op,
                    track,
                    &legacy,
                    chain_inject_json.is_none() && is_demux_mode,
                    duration_ms,
                )?;
                (p, deps)
            }

            DvProcessingMode::InjectRpu {
                rpu_input_index,
                crop_rpu,
                explicit_crop,
            } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let (raw_dep, raw_hevc) = self.ensure_raw_extracted(
                    op.source_input_index,
                    op.source_track_index,
                    None,
                )?;
                let rpu_src = self
                    .graphs
                    .get(*rpu_input_index)
                    .ok_or(PlanError::InvalidInputIndex(*rpu_input_index))?
                    .path
                    .clone();

                let mut deps: Vec<String> = raw_dep.into_iter().collect();
                let mut rpu_to_inject = rpu_src;
                let mut pass_crop_flag = *crop_rpu;

                let resolved_crop = explicit_crop.or_else(|| {
                    if *crop_rpu {
                        self.options
                            .detected_crops
                            .get(&(op.source_input_index, op.source_track_index))
                            .map(|r| r.crop)
                    } else {
                        None
                    }
                });

                if let Some(crop_box) = resolved_crop.filter(|c| !c.is_zero()) {
                    let edit_cfg_path =
                        self.workspace.join(format!("dovi_inj_l5_op{op_idx}.json"));
                    self.prep_files.push(PreparedFile {
                        path: edit_cfg_path.clone(),
                        content: build_dovi_l5_editor_json(crop_box),
                    });
                    let rpu_edited = self.workspace.join(format!("rpu_inj_op{op_idx}_l5.bin"));
                    let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_edited);
                    let n_edit = format!("edit_rpu_inj_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_edit.clone(),
                        label: "Update L5 active area on external RPU (dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin.clone(),
                        args: vec![
                            "editor".into(),
                            "-i".into(),
                            rpu_to_inject.display().to_string(),
                            "-j".into(),
                            edit_cfg_path.display().to_string(),
                            "-o".into(),
                            rpu_part.display().to_string(),
                        ],
                        working_dir: None,
                        pipe_producer: None,
                        depends_on: Vec::new(),
                        expected_outputs: vec![rpu_edited.clone()],
                        atomic_commits: vec![(rpu_part, rpu_edited.clone())],
                        duration_hint_ms: None,
                    });
                    deps.push(n_edit);
                    rpu_to_inject = rpu_edited;
                    pass_crop_flag = false;
                }

                let out_hevc = stage1_dest("rpu_injected");
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let mut args = Vec::new();
                if drop_h10p {
                    args.push("--drop-hdr10plus".into());
                }
                if pass_crop_flag {
                    args.push("-c".into());
                }
                args.extend([
                    "inject-rpu".into(),
                    "-i".into(),
                    raw_hevc.display().to_string(),
                    "--rpu-in".into(),
                    rpu_to_inject.display().to_string(),
                    "-o".into(),
                    out_part.display().to_string(),
                ]);

                let n_inj = format!("inject_rpu_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_inj.clone(),
                    label: if drop_h10p {
                        "Inject external RPU and drop HDR10+ (dovi_tool)".into()
                    } else {
                        "Inject external RPU into HEVC stream (dovi_tool)".into()
                    },
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_hevc.clone()],
                    atomic_commits: vec![(out_part, out_hevc.clone())],
                    duration_hint_ms: duration_ms,
                });
                (out_hevc, vec![n_inj])
            }

            DvProcessingMode::MuxExternalEl {
                el_input_index,
                discard_el,
            } => {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let (bl_dep, bl_hevc) = self.ensure_raw_extracted(
                    op.source_input_index,
                    op.source_track_index,
                    None,
                )?;
                let mut deps: Vec<String> = bl_dep.into_iter().collect();

                let el_graph = self
                    .graphs
                    .get(*el_input_index)
                    .ok_or(PlanError::InvalidInputIndex(*el_input_index))?;
                let el_hevc = if el_graph.container.is_container() {
                    let el_vid = el_graph
                        .tracks
                        .iter()
                        .find(|t| t.kind == TrackKind::Video)
                        .ok_or(PlanError::InvalidTrackRef {
                            input: *el_input_index,
                            track: 0,
                        })?;
                    let (el_dep, el_path) =
                        self.ensure_raw_extracted(*el_input_index, el_vid.index, None)?;
                    if let Some(d) = el_dep {
                        deps.push(d);
                    }
                    el_path
                } else {
                    el_graph.path.clone()
                };

                let out_hevc = stage1_dest(if *discard_el { "dv_el_rpu" } else { "dv_p7_muxed" });
                let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
                let mut args = Vec::new();
                if drop_h10p {
                    args.push("--drop-hdr10plus".into());
                }
                args.extend([
                    "mux".into(),
                    "--bl".into(),
                    bl_hevc.display().to_string(),
                    "--el".into(),
                    el_hevc.display().to_string(),
                ]);
                if *discard_el {
                    args.push("--discard".into());
                }
                args.extend(["-o".into(), out_part.display().to_string()]);

                let n_mux = format!("mux_dv_el_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_mux.clone(),
                    label: if *discard_el {
                        "Mux external EL (RPU only) into BL (dovi_tool)".into()
                    } else {
                        "Mux external Enhancement Layer into BL -> DV Profile 7 (dovi_tool)".into()
                    },
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_hevc.clone()],
                    atomic_commits: vec![(out_part, out_hevc.clone())],
                    duration_hint_ms: duration_ms,
                });
                (out_hevc, vec![n_mux])
            }
        };

        if let Some(json_input_index) = chain_inject_json {
            let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
            let json_src = self
                .graphs
                .get(json_input_index)
                .ok_or(PlanError::InvalidInputIndex(json_input_index))?
                .path
                .clone();
            let out_hevc = final_dest("dv_hdr10plus");
            let out_part = ScratchManager::part_path_preserving_ext(&out_hevc);
            let n_inj = format!("inject_hdr10plus_op{op_idx}");
            self.nodes.push(ExecutableNode {
                id: n_inj.clone(),
                label: "Inject external HDR10+ JSON into processed DV stream (hdr10plus_tool)".into(),
                tool: ToolKind::Hdr10PlusTool,
                resource: NodeResource::CpuIo,
                program: hdr_bin,
                args: vec![
                    "inject".into(),
                    "-i".into(),
                    stage1_hevc.display().to_string(),
                    "-j".into(),
                    json_src.display().to_string(),
                    "-o".into(),
                    out_part.display().to_string(),
                ],
                working_dir: None,
                pipe_producer: None,
                depends_on: stage1_deps,
                expected_outputs: vec![out_hevc.clone()],
                atomic_commits: vec![(out_part, out_hevc.clone())],
                duration_hint_ms: duration_ms,
            });
            return Ok((out_hevc, vec![n_inj], true));
        }

        Ok((stage1_hevc, stage1_deps, true))
    }

    fn plan_demux_sidecars(
        &mut self,
        output_dir: &Path,
        filename_prefix: Option<&str>,
        sidecars: &[DemuxSidecarSpec],
    ) -> Result<(), PlanError> {
        if sidecars.is_empty() {
            return Ok(());
        }
        let prefix = filename_prefix
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.demux_prefix());
        let total_video_tracks: usize = self
            .graphs
            .iter()
            .map(|g| g.tracks.iter().filter(|t| t.kind == TrackKind::Video).count())
            .sum();
        let multi_video = self.graphs.len() > 1 || total_video_tracks > 1;

        let mut grouped: BTreeMap<(usize, u32), Vec<&DemuxSidecarSpec>> = BTreeMap::new();
        for sc in sidecars {
            grouped
                .entry((sc.source_input_index, sc.source_track_index))
                .or_default()
                .push(sc);
        }

        for ((in_idx, trk_idx), group) in grouped {
            let (graph, _track) = self.get_graph_and_track(in_idx, trk_idx)?;
            let duration_ms = graph.duration_ms;

            let pipe_producer = self.try_hevc_pipe_producer(in_idx, trk_idx)?;
            let (deps, raw_hevc_opt): (Vec<String>, Option<PathBuf>) = if pipe_producer.is_some() {
                (Vec::new(), None)
            } else {
                let (raw_dep, raw_hevc) = self.ensure_raw_extracted(in_idx, trk_idx, None)?;
                (raw_dep.into_iter().collect(), Some(raw_hevc))
            };
            let input_arg = match &raw_hevc_opt {
                Some(p) => p.display().to_string(),
                None => "-".into(),
            };

            let make_dest = |builder: &mut Self, override_name: &Option<String>, suffix: &str| {
                let desired = match override_name.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    Some(custom) => output_dir.join(custom),
                    None if multi_video => {
                        output_dir.join(format!("{prefix}_in{in_idx}_t{trk_idx:02}_{suffix}"))
                    }
                    None => output_dir.join(format!("{prefix}_{suffix}")),
                };
                builder.claim_demux_file(desired)
            };

            let bl_spec = group
                .iter()
                .copied()
                .find(|s| matches!(s.kind, DemuxSidecarKind::DolbyVisionBaseLayer));
            let el_spec = group
                .iter()
                .copied()
                .find(|s| matches!(s.kind, DemuxSidecarKind::DolbyVisionEnhancementLayer));

            // Coalesce BL + EL into a single `dovi_tool demux` pass when both are selected.
            if let (Some(bl), Some(el)) = (bl_spec, el_spec) {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let bl_dest = make_dest(self, &bl.filename_override, "BL.hevc");
                let bl_part = ScratchManager::part_path_preserving_ext(&bl_dest);
                let el_dest = make_dest(self, &el.filename_override, "EL.hevc");
                let el_part = ScratchManager::part_path_preserving_ext(&el_dest);
                self.nodes.push(ExecutableNode {
                    id: format!("demux_sidecar_dv_bl_el_in{in_idx}_t{trk_idx}"),
                    label: if pipe_producer.is_some() {
                        "Streaming Pipe DV Base + Enhancement Layer (ffmpeg | dovi_tool demux)".into()
                    } else {
                        "Demux DV Base + Enhancement Layer (dovi_tool demux)".into()
                    },
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args: vec![
                        "demux".into(),
                        input_arg.clone(),
                        "--bl-out".into(),
                        bl_part.display().to_string(),
                        "--el-out".into(),
                        el_part.display().to_string(),
                    ],
                    working_dir: None,
                    pipe_producer: pipe_producer.clone(),
                    depends_on: deps.clone(),
                    expected_outputs: vec![bl_dest.clone(), el_dest.clone()],
                    atomic_commits: vec![(bl_part, bl_dest), (el_part, el_dest)],
                    duration_hint_ms: duration_ms,
                });
            } else if let Some(bl) = bl_spec {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let bl_dest = make_dest(self, &bl.filename_override, "BL.hevc");
                let bl_part = ScratchManager::part_path_preserving_ext(&bl_dest);
                self.nodes.push(ExecutableNode {
                    id: format!("demux_sidecar_dv_bl_in{in_idx}_t{trk_idx}"),
                    label: if pipe_producer.is_some() {
                        "Streaming Pipe DV Base Layer (ffmpeg | dovi_tool remove)".into()
                    } else {
                        "Extract DV Base Layer (BL.hevc) (dovi_tool remove)".into()
                    },
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args: vec![
                        "remove".into(),
                        input_arg.clone(),
                        "-o".into(),
                        bl_part.display().to_string(),
                    ],
                    working_dir: None,
                    pipe_producer: pipe_producer.clone(),
                    depends_on: deps.clone(),
                    expected_outputs: vec![bl_dest.clone()],
                    atomic_commits: vec![(bl_part, bl_dest)],
                    duration_hint_ms: duration_ms,
                });
            } else if let Some(el) = el_spec {
                let dovi_bin = self.tool(ToolKind::DoviTool)?;
                let el_dest = make_dest(self, &el.filename_override, "EL.hevc");
                let el_part = ScratchManager::part_path_preserving_ext(&el_dest);
                self.nodes.push(ExecutableNode {
                    id: format!("demux_sidecar_dv_el_in{in_idx}_t{trk_idx}"),
                    label: if pipe_producer.is_some() {
                        "Streaming Pipe DV Enhancement Layer (ffmpeg | dovi_tool demux --el-only)".into()
                    } else {
                        "Extract DV Enhancement Layer (EL.hevc) (dovi_tool demux --el-only)".into()
                    },
                    tool: ToolKind::DoviTool,
                    resource: NodeResource::CpuIo,
                    program: dovi_bin,
                    args: vec![
                        "demux".into(),
                        "--el-only".into(),
                        input_arg.clone(),
                        "--el-out".into(),
                        el_part.display().to_string(),
                    ],
                    working_dir: None,
                    pipe_producer: pipe_producer.clone(),
                    depends_on: deps.clone(),
                    expected_outputs: vec![el_dest.clone()],
                    atomic_commits: vec![(el_part, el_dest)],
                    duration_hint_ms: duration_ms,
                });
            }

            for sc in &group {
                match &sc.kind {
                    DemuxSidecarKind::DolbyVisionBaseLayer
                    | DemuxSidecarKind::DolbyVisionEnhancementLayer => {}
                    DemuxSidecarKind::DolbyVisionRpu {
                        convert_to_81,
                        crop_rpu,
                    } => {
                        let dovi_bin = self.tool(ToolKind::DoviTool)?;
                        let rpu_dest = make_dest(self, &sc.filename_override, "RPU.bin");
                        let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_dest);
                        let mut args = Vec::new();
                        if *crop_rpu {
                            args.push("-c".into());
                        }
                        if *convert_to_81 {
                            args.extend(["-m".into(), "2".into()]);
                        }
                        args.extend([
                            "extract-rpu".into(),
                            input_arg.clone(),
                            "-o".into(),
                            rpu_part.display().to_string(),
                        ]);
                        self.nodes.push(ExecutableNode {
                            id: format!("demux_sidecar_rpu_in{in_idx}_t{trk_idx}"),
                            label: if pipe_producer.is_some() {
                                "Streaming Pipe Dolby Vision RPU (.bin) (ffmpeg | dovi_tool)".into()
                            } else {
                                "Extract Dolby Vision RPU (.bin) (dovi_tool)".into()
                            },
                            tool: ToolKind::DoviTool,
                            resource: NodeResource::CpuIo,
                            program: dovi_bin,
                            args,
                            working_dir: None,
                            pipe_producer: pipe_producer.clone(),
                            depends_on: deps.clone(),
                            expected_outputs: vec![rpu_dest.clone()],
                            atomic_commits: vec![(rpu_part, rpu_dest)],
                            duration_hint_ms: duration_ms,
                        });
                    }
                    DemuxSidecarKind::Hdr10PlusJson => {
                        let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                        let json_dest = make_dest(self, &sc.filename_override, "hdr10plus.json");
                        let json_part = ScratchManager::part_path_preserving_ext(&json_dest);
                        self.nodes.push(ExecutableNode {
                            id: format!("demux_sidecar_hdr10plus_in{in_idx}_t{trk_idx}"),
                            label: if pipe_producer.is_some() {
                                "Streaming Pipe HDR10+ metadata (.json) (ffmpeg | hdr10plus_tool)".into()
                            } else {
                                "Extract HDR10+ metadata (.json) (hdr10plus_tool)".into()
                            },
                            tool: ToolKind::Hdr10PlusTool,
                            resource: NodeResource::CpuIo,
                            program: hdr_bin,
                            args: vec![
                                "extract".into(),
                                input_arg.clone(),
                                "-o".into(),
                                json_part.display().to_string(),
                            ],
                            working_dir: None,
                            pipe_producer: pipe_producer.clone(),
                            depends_on: deps.clone(),
                            expected_outputs: vec![json_dest.clone()],
                            atomic_commits: vec![(json_part, json_dest)],
                            duration_hint_ms: duration_ms,
                        });
                    }
                }
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_dynamic_hdr_extracts(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        graph: &MediaGraph,
        track: &Track,
        resolved_crop: Option<CropBox>,
        node_prefix: &str,
        encoder_label: &str,
        deps: &mut Vec<String>,
    ) -> Result<(Option<PathBuf>, Option<PathBuf>), PlanError> {
        let mut rpu_path_opt: Option<PathBuf> = None;
        let mut hdr10plus_path_opt: Option<PathBuf> = None;

        if let TrackDetails::Video(v) = &track.details {
            if v.hdr.dolby_vision.is_some() || v.hdr.has_hdr10_plus {
                let pipe_producer =
                    self.try_hevc_pipe_producer(op.source_input_index, op.source_track_index)?;
                let (raw_deps, raw_hevc_opt) = if pipe_producer.is_some() {
                    (Vec::new(), None)
                } else {
                    let (raw_dep, raw_hevc) = self.ensure_raw_extracted(
                        op.source_input_index,
                        op.source_track_index,
                        None,
                    )?;
                    (raw_dep.into_iter().collect(), Some(raw_hevc))
                };

                if v.hdr.dolby_vision.is_some() {
                    let dovi_bin = self.tool(ToolKind::DoviTool)?;
                    let rpu_file = self
                        .workspace
                        .join(format!("{node_prefix}_rpu_op{op_idx}.bin"));
                    let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_file);
                    let n_rpu = format!("{node_prefix}_extract_rpu_op{op_idx}");
                    let mut dovi_args = Vec::new();
                    if resolved_crop.is_some() {
                        // When cropping black bars during encode, zero out L5 offsets
                        dovi_args.push("-c".into());
                    }
                    let input_arg = match &raw_hevc_opt {
                        Some(p) => p.display().to_string(),
                        None => "-".into(),
                    };
                    dovi_args.extend([
                        "-m".into(),
                        "2".into(),
                        "extract-rpu".into(),
                        input_arg,
                        "-o".into(),
                        rpu_part.display().to_string(),
                    ]);
                    self.nodes.push(ExecutableNode {
                        id: n_rpu.clone(),
                        label: if pipe_producer.is_some() {
                            format!(
                                "Streaming Pipe Profile 8.1 RPU for {encoder_label} (ffmpeg | dovi_tool)"
                            )
                        } else {
                            format!("Extract Profile 8.1 RPU for {encoder_label}")
                        },
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args: dovi_args,
                        working_dir: None,
                        pipe_producer: pipe_producer.clone(),
                        depends_on: raw_deps.clone(),
                        expected_outputs: vec![rpu_file.clone()],
                        atomic_commits: vec![(rpu_part, rpu_file.clone())],
                        duration_hint_ms: graph.duration_ms,
                    });
                    deps.push(n_rpu);
                    rpu_path_opt = Some(rpu_file);
                }

                if v.hdr.has_hdr10_plus {
                    let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                    let json_file = self
                        .workspace
                        .join(format!("{node_prefix}_hdr10plus_op{op_idx}.json"));
                    let json_part = ScratchManager::part_path_preserving_ext(&json_file);
                    let n_hdr = format!("{node_prefix}_extract_hdr10plus_op{op_idx}");
                    let input_arg = match &raw_hevc_opt {
                        Some(p) => p.display().to_string(),
                        None => "-".into(),
                    };
                    self.nodes.push(ExecutableNode {
                        id: n_hdr.clone(),
                        label: if pipe_producer.is_some() {
                            format!(
                                "Streaming Pipe HDR10+ JSON for {encoder_label} (ffmpeg | hdr10plus_tool)"
                            )
                        } else {
                            format!("Extract HDR10+ JSON for {encoder_label}")
                        },
                        tool: ToolKind::Hdr10PlusTool,
                        resource: NodeResource::CpuIo,
                        program: hdr_bin,
                        args: vec![
                            "extract".into(),
                            input_arg,
                            "-o".into(),
                            json_part.display().to_string(),
                        ],
                        working_dir: None,
                        pipe_producer,
                        depends_on: raw_deps,
                        expected_outputs: vec![json_file.clone()],
                        atomic_commits: vec![(json_part, json_file.clone())],
                        duration_hint_ms: graph.duration_ms,
                    });
                    deps.push(n_hdr);
                    hdr10plus_path_opt = Some(json_file);
                }
            }
        }

        Ok((rpu_path_opt, hdr10plus_path_opt))
    }

    fn target_gpu_supports_hw_decode(
        &self,
        vspec: &VideoTranscodeSpec,
        source_codec: &str,
        source_bit_depth: Option<u8>,
    ) -> bool {
        let Some(hw) = self.options.hardware.as_ref() else {
            return true;
        };
        let Some(vendor) = vspec.backend.vendor() else {
            return false;
        };
        let Some(gpu) = hw.find_gpu(vendor, vspec.gpu_device_id) else {
            return true;
        };
        if !gpu.has_decode_info() {
            return true;
        }
        gpu.supports_source_decode(source_codec, source_bit_depth)
    }

    fn plan_video_transcode(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        graph: &MediaGraph,
        track: &Track,
        vspec: &VideoTranscodeSpec,
        is_demux_mode: bool,
    ) -> Result<(PathBuf, Vec<String>, String), PlanError> {
        let (ext, codec_hint) = match vspec.codec {
            TargetVideoCodec::Hevc => ("hevc", "V_MPEGH/ISO/HEVC".to_string()),
            TargetVideoCodec::Av1 => ("ivf", "V_AV1".to_string()),
            TargetVideoCodec::H264 => ("h264", "V_MPEG4/ISO/AVC".to_string()),
        };

        let source_codec = format!("{} {}", track.codec_id, track.codec_name);
        let source_bit_depth_opt = match &track.details {
            TrackDetails::Video(v) => v.bit_depth,
            _ => None,
        };
        let target_can_hw_decode =
            self.target_gpu_supports_hw_decode(vspec, &source_codec, source_bit_depth_opt);
        let rigaya_reader_arg = if target_can_hw_decode {
            "--avhw"
        } else {
            "--avsw"
        };
        let is_rigaya = matches!(
            vspec.backend,
            VideoEncoderBackend::NvEncC
                | VideoEncoderBackend::QsvEncC
                | VideoEncoderBackend::VceEncC
        );
        if is_rigaya && !target_can_hw_decode {
            if let Some(vendor) = vspec.backend.vendor() {
                self.warnings.push(format!(
                    "Track #{}: target {:?} GPU does not support hardware decoding of {}; using software decode (--avsw) with hardware encoding.",
                    track.index,
                    vendor,
                    track.codec_name
                ));
            }
        }

        let out_prefix = if vspec.backend.is_gpu() {
            "gpu_video"
        } else {
            "cpu_video"
        };
        let out_path = if is_demux_mode {
            self.demux_target_path(op, track, ext)
        } else {
            self.workspace.join(format!("{out_prefix}_op{op_idx}.{ext}"))
        };
        let out_part = ScratchManager::part_path_preserving_ext(&out_path);

        let resolved_crop = match vspec.crop {
            VideoCropMode::None => None,
            VideoCropMode::Manual(c) if !c.is_zero() => Some(c),
            VideoCropMode::Manual(_) => None,
            VideoCropMode::AutoCuda | VideoCropMode::AutoHw => self
                .options
                .detected_crops
                .get(&(op.source_input_index, op.source_track_index))
                .map(|r| r.crop)
                .filter(|c| !c.is_zero()),
        };

        let mut deps = Vec::new();
        let codec_arg = match vspec.codec {
            TargetVideoCodec::Hevc => "hevc",
            TargetVideoCodec::Av1 => "av1",
            TargetVideoCodec::H264 => "h264",
        };
        let mux_fmt = match vspec.codec {
            TargetVideoCodec::Hevc => "hevc",
            TargetVideoCodec::Av1 => "ivf",
            TargetVideoCodec::H264 => "h264",
        };
        let node_duration_hint_ms = if vspec.fps_mode == VideoFpsChangeMode::ChangeDuration {
            match (
                graph.duration_ms,
                self.input_recalibrations.get(&op.source_input_index),
            ) {
                (Some(d), Some(recal)) => Some(scale_duration_ms(d, *recal)),
                (d, _) => d,
            }
        } else {
            graph.duration_ms
        };

        match vspec.backend {
            VideoEncoderBackend::NvEncC => {
                let nvencc_bin = self.tool(ToolKind::NvEncC)?;
                let (rpu_path_opt, hdr10plus_path_opt) =
                    if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                        self.plan_dynamic_hdr_extracts(
                            op_idx,
                            op,
                            graph,
                            track,
                            resolved_crop,
                            "nvencc",
                            "NVEncC",
                            &mut deps,
                        )?
                    } else {
                        (None, None)
                    };

                let mut args = vec![
                    "-d".into(),
                    vspec.gpu_device_id.unwrap_or(0).to_string(),
                    rigaya_reader_arg.into(),
                    "-i".into(),
                    graph.path.display().to_string(),
                    "-c".into(),
                    codec_arg.into(),
                    "--output-depth".into(),
                    vspec.bit_depth.to_string(),
                    "--preset".into(),
                    vspec.preset.clone().unwrap_or_else(|| "P6".into()),
                ];

                match vspec.rate_control {
                    VideoRateControl::ConstantQuality { value } => {
                        let q = vspec.backend.quality_range(vspec.codec).clamp(value);
                        args.extend(["--qvbr".into(), format!("{q:.1}")]);
                    }
                    VideoRateControl::AverageBitrate { kbps } => {
                        args.extend(["--vbr".into(), kbps.max(1).to_string()]);
                    }
                }

                append_rigaya_common_args(
                    &mut args,
                    resolved_crop,
                    vspec.resize,
                    vspec.target_fps,
                    vspec.fps_mode,
                    vspec.hdr_mode,
                    rpu_path_opt,
                    hdr10plus_path_opt,
                    &out_part,
                );

                let n_gpu = format!("nvencc_encode_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_gpu.clone(),
                    label: format!(
                        "NVIDIA NVEncC GPU encode ({:?} {}-bit)",
                        vspec.codec, vspec.bit_depth
                    ),
                    tool: ToolKind::NvEncC,
                    resource: NodeResource::Gpu,
                    program: nvencc_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_path.clone()],
                    atomic_commits: vec![(out_part, out_path.clone())],
                    duration_hint_ms: node_duration_hint_ms,
                });

                Ok((out_path, vec![n_gpu], codec_hint))
            }

            VideoEncoderBackend::QsvEncC => {
                let qsvencc_bin = self.tool(ToolKind::QsvEncC)?;
                let (rpu_path_opt, hdr10plus_path_opt) =
                    if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                        self.plan_dynamic_hdr_extracts(
                            op_idx,
                            op,
                            graph,
                            track,
                            resolved_crop,
                            "qsvencc",
                            "QSVEncC",
                            &mut deps,
                        )?
                    } else {
                        (None, None)
                    };

                let mut args = Vec::new();
                // QSVEncC device IDs are 1-based; omit `-d` when None or 0 so QSVEncC auto-selects.
                if let Some(id) = vspec.gpu_device_id.filter(|&id| id > 0) {
                    args.extend(["-d".into(), id.to_string()]);
                }
                args.extend([
                    rigaya_reader_arg.into(),
                    "-i".into(),
                    graph.path.display().to_string(),
                    "-c".into(),
                    codec_arg.into(),
                    "--output-depth".into(),
                    vspec.bit_depth.to_string(),
                    "--quality".into(),
                    normalize_qsv_preset(vspec.preset.as_deref()),
                ]);

                match vspec.rate_control {
                    VideoRateControl::ConstantQuality { value } => {
                        // QSVEncC `--icq` requires an integer (std::stoi).
                        let q = vspec.backend.quality_range(vspec.codec).clamp(value) as u32;
                        args.extend(["--icq".into(), q.to_string()]);
                    }
                    VideoRateControl::AverageBitrate { kbps } => {
                        args.extend(["--vbr".into(), kbps.max(1).to_string()]);
                    }
                }

                append_rigaya_common_args(
                    &mut args,
                    resolved_crop,
                    vspec.resize,
                    vspec.target_fps,
                    vspec.fps_mode,
                    vspec.hdr_mode,
                    rpu_path_opt,
                    hdr10plus_path_opt,
                    &out_part,
                );

                let n_gpu = format!("qsvencc_encode_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_gpu.clone(),
                    label: format!(
                        "Intel QSVEncC GPU encode ({:?} {}-bit)",
                        vspec.codec, vspec.bit_depth
                    ),
                    tool: ToolKind::QsvEncC,
                    resource: NodeResource::Gpu,
                    program: qsvencc_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_path.clone()],
                    atomic_commits: vec![(out_part, out_path.clone())],
                    duration_hint_ms: node_duration_hint_ms,
                });

                Ok((out_path, vec![n_gpu], codec_hint))
            }

            VideoEncoderBackend::VceEncC => {
                let vceencc_bin = self.tool(ToolKind::VceEncC)?;
                let (rpu_path_opt, hdr10plus_path_opt) =
                    if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                        self.plan_dynamic_hdr_extracts(
                            op_idx,
                            op,
                            graph,
                            track,
                            resolved_crop,
                            "vceencc",
                            "VCEEncC",
                            &mut deps,
                        )?
                    } else {
                        (None, None)
                    };

                let mut args = vec![
                    "-d".into(),
                    vspec.gpu_device_id.unwrap_or(0).to_string(),
                    rigaya_reader_arg.into(),
                    "-i".into(),
                    graph.path.display().to_string(),
                    "-c".into(),
                    codec_arg.into(),
                    "--output-depth".into(),
                    vspec.bit_depth.to_string(),
                    "--preset".into(),
                    normalize_vce_preset(vspec.preset.as_deref()),
                ];

                match vspec.rate_control {
                    VideoRateControl::ConstantQuality { value } => {
                        // Use CQP on VCEEncC to avoid AMD 10-bit pre-analysis errors in QVBR mode.
                        let qp = scale_amf_cqp(vspec.codec, value);
                        args.extend(["--cqp".into(), qp.to_string()]);
                    }
                    VideoRateControl::AverageBitrate { kbps } => {
                        args.extend(["--vbr".into(), kbps.max(1).to_string()]);
                    }
                }

                append_rigaya_common_args(
                    &mut args,
                    resolved_crop,
                    vspec.resize,
                    vspec.target_fps,
                    vspec.fps_mode,
                    vspec.hdr_mode,
                    rpu_path_opt,
                    hdr10plus_path_opt,
                    &out_part,
                );

                let n_gpu = format!("vceencc_encode_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_gpu.clone(),
                    label: format!(
                        "AMD VCEEncC GPU encode ({:?} {}-bit)",
                        vspec.codec, vspec.bit_depth
                    ),
                    tool: ToolKind::VceEncC,
                    resource: NodeResource::Gpu,
                    program: vceencc_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_path.clone()],
                    atomic_commits: vec![(out_part, out_path.clone())],
                    duration_hint_ms: node_duration_hint_ms,
                });

                Ok((out_path, vec![n_gpu], codec_hint))
            }

            VideoEncoderBackend::FfmpegNvenc => {
                let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
                let enc_name = match vspec.codec {
                    TargetVideoCodec::Hevc => "hevc_nvenc",
                    TargetVideoCodec::Av1 => "av1_nvenc",
                    TargetVideoCodec::H264 => "h264_nvenc",
                };

                let vfilters = build_ffmpeg_video_filters(
                    resolved_crop,
                    vspec.resize,
                    vspec.target_fps,
                    vspec.fps_mode,
                );
                let source_bit_depth = source_bit_depth_opt.unwrap_or(8);
                let zero_copy_cuda = target_can_hw_decode
                    && vfilters.is_empty()
                    && vspec.bit_depth == source_bit_depth;

                let mut args = vec![
                    "-nostdin".into(),
                    "-hide_banner".into(),
                    "-loglevel".into(),
                    "warning".into(),
                    "-stats".into(),
                    "-y".into(),
                    "-threads".into(),
                    "0".into(),
                ];
                if target_can_hw_decode {
                    args.extend([
                        "-hwaccel".into(),
                        "cuda".into(),
                        "-hwaccel_device".into(),
                        vspec.gpu_device_id.unwrap_or(0).to_string(),
                    ]);
                    if zero_copy_cuda {
                        args.extend(["-hwaccel_output_format".into(), "cuda".into()]);
                    }
                } else {
                    let alt_hwaccel = self
                        .options
                        .hardware
                        .as_ref()
                        .and_then(|hw| hw.preferred_crop_hwaccel_for(Some(&source_codec), source_bit_depth_opt));
                    if alt_hwaccel == Some("qsv") {
                        let sys_fmt = if source_bit_depth >= 10 { "p010le" } else { "nv12" };
                        args.extend(["-hwaccel".into(), "qsv".into(), "-hwaccel_output_format".into(), sys_fmt.into()]);
                        self.warnings.push(format!(
                            "Track #{}: NVIDIA GPU cannot hardware-decode {}; offloading decode to Intel QSV ({sys_fmt}) before NVENC encode.",
                            track.index, track.codec_name
                        ));
                    } else {
                        self.warnings.push(format!(
                            "Track #{}: NVIDIA GPU cannot hardware-decode {}; using CPU software decode before NVENC encode.",
                            track.index, track.codec_name
                        ));
                    }
                }
                args.extend([
                    "-i".into(),
                    graph.path.display().to_string(),
                    "-map".into(),
                    format!("0:{stream_idx}"),
                    "-map_metadata".into(),
                    "-1".into(),
                    "-an".into(),
                    "-sn".into(),
                    "-dn".into(),
                    "-c:v".into(),
                    enc_name.into(),
                ]);
                if let Some(gpu_id) = vspec.gpu_device_id {
                    args.extend(["-gpu".into(), gpu_id.to_string()]);
                }
                args.extend([
                    "-preset".into(),
                    vspec
                        .preset
                        .clone()
                        .unwrap_or_else(|| "p6".into())
                        .to_ascii_lowercase(),
                ]);

                if vspec.bit_depth == 10 {
                    if !zero_copy_cuda {
                        args.extend(["-pix_fmt".into(), "p010le".into()]);
                    }
                    if vspec.codec == TargetVideoCodec::Hevc {
                        args.extend(["-profile:v".into(), "main10".into()]);
                    }
                }

                match vspec.rate_control {
                    VideoRateControl::ConstantQuality { value } => {
                        let q = vspec.backend.quality_range(vspec.codec).clamp(value);
                        args.extend([
                            "-rc".into(),
                            "vbr".into(),
                            "-cq".into(),
                            format!("{q:.1}"),
                            "-b:v".into(),
                            "0".into(),
                        ]);
                    }
                    VideoRateControl::AverageBitrate { kbps } => {
                        args.extend(["-b:v".into(), format!("{}k", kbps.max(1))]);
                    }
                }

                if !vfilters.is_empty() {
                    args.extend(["-vf".into(), vfilters.join(",")]);
                }
                append_ffmpeg_fps_output_args(
                    &mut args,
                    vspec.codec,
                    vspec.target_fps,
                    vspec.fps_mode,
                );

                args.extend(["-f".into(), mux_fmt.into(), out_part.display().to_string()]);

                let n_gpu = format!("ffmpeg_nvenc_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_gpu.clone(),
                    label: format!(
                        "FFmpeg NVENC GPU encode ({enc_name} {}-bit)",
                        vspec.bit_depth
                    ),
                    tool: ToolKind::Ffmpeg,
                    resource: NodeResource::Gpu,
                    program: ffmpeg_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_path.clone()],
                    atomic_commits: vec![(out_part, out_path.clone())],
                    duration_hint_ms: node_duration_hint_ms,
                });

                Ok((out_path, vec![n_gpu], codec_hint))
            }

            VideoEncoderBackend::FfmpegQsv => {
                let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
                let enc_name = match vspec.codec {
                    TargetVideoCodec::Hevc => "hevc_qsv",
                    TargetVideoCodec::Av1 => "av1_qsv",
                    TargetVideoCodec::H264 => "h264_qsv",
                };

                let vfilters = build_ffmpeg_video_filters(
                    resolved_crop,
                    vspec.resize,
                    vspec.target_fps,
                    vspec.fps_mode,
                );
                let source_bit_depth = source_bit_depth_opt.unwrap_or(8);
                let zero_copy_qsv = target_can_hw_decode
                    && vfilters.is_empty()
                    && vspec.bit_depth == source_bit_depth;

                let mut args = vec![
                    "-nostdin".into(),
                    "-hide_banner".into(),
                    "-loglevel".into(),
                    "warning".into(),
                    "-stats".into(),
                    "-y".into(),
                    "-threads".into(),
                    "0".into(),
                ];
                if zero_copy_qsv {
                    args.extend([
                        "-hwaccel".into(),
                        "qsv".into(),
                        "-hwaccel_output_format".into(),
                        "qsv".into(),
                    ]);
                } else if target_can_hw_decode {
                    // Use D3D11VA for clean system-memory transfer when software filters or p010le apply.
                    args.extend(["-hwaccel".into(), "d3d11va".into()]);
                } else {
                    let alt_hwaccel = self
                        .options
                        .hardware
                        .as_ref()
                        .and_then(|hw| hw.preferred_crop_hwaccel_for(Some(&source_codec), source_bit_depth_opt));
                    if alt_hwaccel == Some("cuda") {
                        args.extend(["-hwaccel".into(), "cuda".into()]);
                        self.warnings.push(format!(
                            "Track #{}: Intel QSV cannot hardware-decode {}; offloading decode to NVIDIA CUDA before QSV encode.",
                            track.index, track.codec_name
                        ));
                    } else {
                        self.warnings.push(format!(
                            "Track #{}: Intel QSV cannot hardware-decode {}; using CPU software decode before QSV encode.",
                            track.index, track.codec_name
                        ));
                    }
                }
                args.extend([
                    "-i".into(),
                    graph.path.display().to_string(),
                    "-map".into(),
                    format!("0:{stream_idx}"),
                    "-map_metadata".into(),
                    "-1".into(),
                    "-an".into(),
                    "-sn".into(),
                    "-dn".into(),
                    "-c:v".into(),
                    enc_name.into(),
                    "-preset".into(),
                    normalize_ffmpeg_qsv_preset(vspec.preset.as_deref()),
                ]);

                if vspec.bit_depth == 10 {
                    if !zero_copy_qsv {
                        args.extend(["-pix_fmt".into(), "p010le".into()]);
                    }
                    if vspec.codec == TargetVideoCodec::Hevc {
                        args.extend(["-profile:v".into(), "main10".into()]);
                    }
                }

                match vspec.rate_control {
                    VideoRateControl::ConstantQuality { value } => {
                        let q = vspec.backend.quality_range(vspec.codec).clamp(value) as u32;
                        args.extend(["-global_quality".into(), q.to_string()]);
                    }
                    VideoRateControl::AverageBitrate { kbps } => {
                        args.extend(["-b:v".into(), format!("{}k", kbps.max(1))]);
                    }
                }

                if !vfilters.is_empty() {
                    args.extend(["-vf".into(), vfilters.join(",")]);
                }
                append_ffmpeg_fps_output_args(
                    &mut args,
                    vspec.codec,
                    vspec.target_fps,
                    vspec.fps_mode,
                );

                args.extend(["-f".into(), mux_fmt.into(), out_part.display().to_string()]);

                let n_gpu = format!("ffmpeg_qsv_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_gpu.clone(),
                    label: format!(
                        "FFmpeg QSV GPU encode ({enc_name} {}-bit)",
                        vspec.bit_depth
                    ),
                    tool: ToolKind::Ffmpeg,
                    resource: NodeResource::Gpu,
                    program: ffmpeg_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_path.clone()],
                    atomic_commits: vec![(out_part, out_path.clone())],
                    duration_hint_ms: node_duration_hint_ms,
                });

                Ok((out_path, vec![n_gpu], codec_hint))
            }

            VideoEncoderBackend::FfmpegAmf => {
                let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
                let enc_name = match vspec.codec {
                    TargetVideoCodec::Hevc => "hevc_amf",
                    TargetVideoCodec::Av1 => "av1_amf",
                    TargetVideoCodec::H264 => "h264_amf",
                };

                let vfilters = build_ffmpeg_video_filters(
                    resolved_crop,
                    vspec.resize,
                    vspec.target_fps,
                    vspec.fps_mode,
                );
                let source_bit_depth = source_bit_depth_opt.unwrap_or(8);
                let zero_copy_d3d11 = target_can_hw_decode
                    && vfilters.is_empty()
                    && vspec.bit_depth == source_bit_depth;

                let mut args = vec![
                    "-nostdin".into(),
                    "-hide_banner".into(),
                    "-loglevel".into(),
                    "warning".into(),
                    "-stats".into(),
                    "-y".into(),
                    "-threads".into(),
                    "0".into(),
                ];
                if target_can_hw_decode {
                    args.extend(["-hwaccel".into(), "d3d11va".into()]);
                    if zero_copy_d3d11 {
                        args.extend(["-hwaccel_output_format".into(), "d3d11".into()]);
                    }
                } else {
                    let alt_hwaccel = self
                        .options
                        .hardware
                        .as_ref()
                        .and_then(|hw| hw.preferred_crop_hwaccel_for(Some(&source_codec), source_bit_depth_opt));
                    if alt_hwaccel == Some("cuda") {
                        args.extend(["-hwaccel".into(), "cuda".into()]);
                        self.warnings.push(format!(
                            "Track #{}: AMD GPU cannot hardware-decode {}; offloading decode to NVIDIA CUDA before AMF encode.",
                            track.index, track.codec_name
                        ));
                    } else if alt_hwaccel == Some("qsv") {
                        let sys_fmt = if source_bit_depth >= 10 { "p010le" } else { "nv12" };
                        args.extend(["-hwaccel".into(), "qsv".into(), "-hwaccel_output_format".into(), sys_fmt.into()]);
                        self.warnings.push(format!(
                            "Track #{}: AMD GPU cannot hardware-decode {}; offloading decode to Intel QSV ({sys_fmt}) before AMF encode.",
                            track.index, track.codec_name
                        ));
                    } else {
                        self.warnings.push(format!(
                            "Track #{}: AMD GPU cannot hardware-decode {}; using CPU software decode before AMF encode.",
                            track.index, track.codec_name
                        ));
                    }
                }
                args.extend([
                    "-i".into(),
                    graph.path.display().to_string(),
                    "-map".into(),
                    format!("0:{stream_idx}"),
                    "-map_metadata".into(),
                    "-1".into(),
                    "-an".into(),
                    "-sn".into(),
                    "-dn".into(),
                    "-c:v".into(),
                    enc_name.into(),
                    "-quality".into(),
                    normalize_ffmpeg_amf_quality(vspec.preset.as_deref()),
                ]);

                if vspec.bit_depth == 10 {
                    if !zero_copy_d3d11 {
                        args.extend(["-pix_fmt".into(), "p010le".into()]);
                    }
                    if vspec.codec == TargetVideoCodec::Hevc {
                        args.extend(["-profile:v".into(), "main10".into()]);
                    }
                }

                match vspec.rate_control {
                    VideoRateControl::ConstantQuality { value } => {
                        let q = scale_amf_cqp(vspec.codec, value).to_string();
                        args.extend([
                            "-rc".into(),
                            "cqp".into(),
                            "-qp_i".into(),
                            q.clone(),
                            "-qp_p".into(),
                            q.clone(),
                        ]);
                        // FFmpeg `hevc_amf` does not expose `-qp_b`.
                        if vspec.codec != TargetVideoCodec::Hevc {
                            args.extend(["-qp_b".into(), q]);
                        }
                    }
                    VideoRateControl::AverageBitrate { kbps } => {
                        args.extend([
                            "-rc".into(),
                            "vbr_peak".into(),
                            "-b:v".into(),
                            format!("{}k", kbps.max(1)),
                        ]);
                    }
                }

                if !vfilters.is_empty() {
                    args.extend(["-vf".into(), vfilters.join(",")]);
                }
                append_ffmpeg_fps_output_args(
                    &mut args,
                    vspec.codec,
                    vspec.target_fps,
                    vspec.fps_mode,
                );

                args.extend(["-f".into(), mux_fmt.into(), out_part.display().to_string()]);

                let n_gpu = format!("ffmpeg_amf_op{op_idx}");
                self.nodes.push(ExecutableNode {
                    id: n_gpu.clone(),
                    label: format!(
                        "FFmpeg AMF GPU encode ({enc_name} {}-bit)",
                        vspec.bit_depth
                    ),
                    tool: ToolKind::Ffmpeg,
                    resource: NodeResource::Gpu,
                    program: ffmpeg_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: deps,
                    expected_outputs: vec![out_path.clone()],
                    atomic_commits: vec![(out_part, out_path.clone())],
                    duration_hint_ms: node_duration_hint_ms,
                });

                Ok((out_path, vec![n_gpu], codec_hint))
            }

            VideoEncoderBackend::FfmpegCpu => {
                let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
                let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
                let enc_name = match vspec.codec {
                    TargetVideoCodec::Hevc => "libx265",
                    TargetVideoCodec::H264 => "libx264",
                    TargetVideoCodec::Av1 => {
                        return Err(PlanError::UnsupportedCodecForBackend {
                            codec: vspec.codec,
                            backend: vspec.backend,
                        });
                    }
                };

                let mut hdr_extract_deps = Vec::new();
                let (rpu_path_opt, hdr10plus_path_opt) = if vspec.codec == TargetVideoCodec::Hevc
                    && vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr
                {
                    self.plan_dynamic_hdr_extracts(
                        op_idx,
                        op,
                        graph,
                        track,
                        resolved_crop,
                        "x265",
                        "libx265",
                        &mut hdr_extract_deps,
                    )?
                } else {
                    (None, None)
                };

                let needs_post_inject = rpu_path_opt.is_some() || hdr10plus_path_opt.is_some();
                let (raw_out, raw_part) = if needs_post_inject {
                    let raw = self.workspace.join(format!("cpu_video_op{op_idx}_raw.{ext}"));
                    let part = ScratchManager::part_path_preserving_ext(&raw);
                    (raw, part)
                } else {
                    (out_path.clone(), out_part.clone())
                };

                let vfilters = build_ffmpeg_video_filters(
                    resolved_crop,
                    vspec.resize,
                    vspec.target_fps,
                    vspec.fps_mode,
                );

                let mut args = vec![
                    "-nostdin".into(),
                    "-hide_banner".into(),
                    "-loglevel".into(),
                    "warning".into(),
                    "-stats".into(),
                    "-y".into(),
                    "-threads".into(),
                    "0".into(),
                    "-i".into(),
                    graph.path.display().to_string(),
                    "-map".into(),
                    format!("0:{stream_idx}"),
                    "-map_metadata".into(),
                    "-1".into(),
                    "-an".into(),
                    "-sn".into(),
                    "-dn".into(),
                    "-c:v".into(),
                    enc_name.into(),
                    "-preset".into(),
                    normalize_x26x_preset(vspec.preset.as_deref()),
                ];

                if vspec.bit_depth >= 10 {
                    args.extend(["-pix_fmt".into(), "yuv420p10le".into()]);
                    if vspec.codec == TargetVideoCodec::Hevc {
                        args.extend(["-profile:v".into(), "main10".into()]);
                    } else if vspec.codec == TargetVideoCodec::H264 {
                        args.extend(["-profile:v".into(), "high10".into()]);
                    }
                } else {
                    args.extend(["-pix_fmt".into(), "yuv420p".into()]);
                    if vspec.codec == TargetVideoCodec::H264 {
                        args.extend(["-profile:v".into(), "high".into()]);
                    }
                }

                match vspec.rate_control {
                    VideoRateControl::ConstantQuality { value } => {
                        let q = vspec.backend.quality_range(vspec.codec).clamp(value);
                        args.extend(["-crf".into(), format!("{q:.1}")]);
                    }
                    VideoRateControl::AverageBitrate { kbps } => {
                        args.extend(["-b:v".into(), format!("{}k", kbps.max(1))]);
                    }
                }

                if vspec.codec == TargetVideoCodec::Hevc {
                    let x265_params = match vspec.hdr_mode {
                        VideoHdrEncodeMode::PreserveDynamicHdr | VideoHdrEncodeMode::Hdr10Only => {
                            let video_details = match &track.details {
                                TrackDetails::Video(v) => Some(v),
                                _ => None,
                            };
                            let is_pure_hlg = video_details.is_some_and(|v| {
                                v.hdr.is_hlg && !v.hdr.is_hdr10 && v.hdr.dolby_vision.is_none()
                            });
                            if is_pure_hlg {
                                "repeat-headers=1:aud=1:colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc:range=limited".to_string()
                            } else {
                                let mut params = if vspec.bit_depth >= 10 {
                                    String::from("hdr10=1:hdr10-opt=1:")
                                } else {
                                    String::new()
                                };
                                params.push_str(
                                    "repeat-headers=1:aud=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:range=limited",
                                );
                                if let Some(v) = video_details {
                                    if v.hdr.max_cll.is_some() || v.hdr.max_fall.is_some() {
                                        params.push_str(&format!(
                                            ":max-cll={},{}",
                                            v.hdr.max_cll.unwrap_or(0),
                                            v.hdr.max_fall.unwrap_or(0)
                                        ));
                                    }
                                }
                                params
                            }
                        }
                        VideoHdrEncodeMode::Sdr => "repeat-headers=1:aud=1".to_string(),
                    };
                    args.extend(["-x265-params".into(), x265_params]);
                } else if vspec.codec == TargetVideoCodec::H264 {
                    args.extend(["-x264-params".into(), "aud=1".into()]);
                }

                if !vfilters.is_empty() {
                    args.extend(["-vf".into(), vfilters.join(",")]);
                }
                append_ffmpeg_fps_output_args(
                    &mut args,
                    vspec.codec,
                    vspec.target_fps,
                    vspec.fps_mode,
                );

                args.extend(["-f".into(), mux_fmt.into(), raw_part.display().to_string()]);

                let n_cpu = format!("ffmpeg_cpu_op{op_idx}");
                let enc_label = if vspec.codec == TargetVideoCodec::Hevc {
                    "x265"
                } else {
                    "x264"
                };
                self.nodes.push(ExecutableNode {
                    id: n_cpu.clone(),
                    label: format!(
                        "CPU {enc_label} software encode ({:?} {}-bit)",
                        vspec.codec, vspec.bit_depth
                    ),
                    tool: ToolKind::Ffmpeg,
                    resource: NodeResource::CpuIo,
                    program: ffmpeg_bin,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: Vec::new(),
                    expected_outputs: vec![raw_out.clone()],
                    atomic_commits: vec![(raw_part, raw_out.clone())],
                    duration_hint_ms: node_duration_hint_ms,
                });

                if !needs_post_inject {
                    return Ok((out_path, vec![n_cpu], codec_hint));
                }

                let mut current_input = raw_out;
                let mut current_dep = n_cpu;

                if let Some(rpu_file) = rpu_path_opt {
                    let dovi_bin = self.tool(ToolKind::DoviTool)?;
                    let is_final = hdr10plus_path_opt.is_none();
                    let (step_out, step_part) = if is_final {
                        (out_path.clone(), out_part.clone())
                    } else {
                        let next = self.workspace.join(format!("cpu_video_op{op_idx}_rpu.hevc"));
                        let part = ScratchManager::part_path_preserving_ext(&next);
                        (next, part)
                    };
                    let n_inj = format!("x265_inject_rpu_op{op_idx}");
                    let rpu_dep = format!("x265_extract_rpu_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_inj.clone(),
                        label: "Inject Profile 8.1 RPU into x265 HEVC (dovi_tool)".into(),
                        tool: ToolKind::DoviTool,
                        resource: NodeResource::CpuIo,
                        program: dovi_bin,
                        args: vec![
                            "inject-rpu".into(),
                            "-i".into(),
                            current_input.display().to_string(),
                            "--rpu-in".into(),
                            rpu_file.display().to_string(),
                            "-o".into(),
                            step_part.display().to_string(),
                        ],
                        working_dir: None,
                        pipe_producer: None,
                        depends_on: vec![current_dep, rpu_dep],
                        expected_outputs: vec![step_out.clone()],
                        atomic_commits: vec![(step_part, step_out.clone())],
                        duration_hint_ms: node_duration_hint_ms,
                    });
                    current_input = step_out;
                    current_dep = n_inj;
                }

                if let Some(hdr10p_file) = hdr10plus_path_opt {
                    let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                    let n_inj = format!("x265_inject_hdr10plus_op{op_idx}");
                    let h10p_dep = format!("x265_extract_hdr10plus_op{op_idx}");
                    self.nodes.push(ExecutableNode {
                        id: n_inj.clone(),
                        label: "Inject HDR10+ metadata into x265 HEVC (hdr10plus_tool)".into(),
                        tool: ToolKind::Hdr10PlusTool,
                        resource: NodeResource::CpuIo,
                        program: hdr_bin,
                        args: vec![
                            "inject".into(),
                            "-i".into(),
                            current_input.display().to_string(),
                            "-j".into(),
                            hdr10p_file.display().to_string(),
                            "-o".into(),
                            out_part.display().to_string(),
                        ],
                        working_dir: None,
                        pipe_producer: None,
                        depends_on: vec![current_dep, h10p_dep],
                        expected_outputs: vec![out_path.clone()],
                        atomic_commits: vec![(out_part, out_path.clone())],
                        duration_hint_ms: node_duration_hint_ms,
                    });
                    current_dep = n_inj;
                }

                Ok((out_path, vec![current_dep], codec_hint))
            }
        }
    }

    fn plan_audio_transcode(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        graph: &MediaGraph,
        track: &Track,
        aspec: &AudioTranscodeSpec,
        is_demux_mode: bool,
        recal_opt: Option<InputSpeedRecalibration>,
    ) -> Result<(PathBuf, Vec<String>, String), PlanError> {
        let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
        let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);

        let (ext, ff_codec, codec_hint, default_bitrate_kbps) =
            audio_target_params(aspec.target_codec);

        let out_path = if is_demux_mode {
            self.demux_target_path(op, track, ext)
        } else {
            self.workspace.join(format!("audio_op{op_idx}.{ext}"))
        };
        let out_part = ScratchManager::part_path_preserving_ext(&out_path);

        let target_channels = aspec.channels.map(|c| {
            if aspec.target_codec == TargetAudioCodec::Ac3 {
                c.min(6)
            } else {
                c
            }
        });

        let source_sr = match &track.details {
            TrackDetails::Audio(a) => a.sample_rate_hz.unwrap_or(48000),
            _ => 48000,
        };
        let target_sr = aspec.sample_rate_hz.unwrap_or(source_sr);

        if let Some(speed) = &aspec.speed_conversion {
            let factor = speed_factor(speed.mode);
            let mut filter_chain = if speed.preserve_pitch {
                let mut chain = format!(
                    "rubberband=tempo={factor:.9}:pitch=1.0:formant=preserved:pitchq=quality:channels=together"
                );
                if aspec.sample_rate_hz.is_some() && target_sr != source_sr {
                    chain.push_str(&format!(
                        ",aresample={target_sr}:resampler=soxr:precision=33:dither_method=triangular"
                    ));
                }
                chain
            } else {
                let effective_rate = (source_sr as f64) * factor;
                format!(
                    "asetrate={effective_rate:.6},aresample={target_sr}:resampler=soxr:precision=33:dither_method=triangular"
                )
            };
            // When preserve_pitch=true and target_sr == source_sr even with an explicit sample_rate_hz,
            // keep consistency and avoid double resampling.
            let _ = &mut filter_chain;
            let has_aresample_in_chain = filter_chain.contains("aresample=");

            let mut args = vec![
                "-nostdin".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "warning".into(),
                "-stats".into(),
                "-y".into(),
                "-threads".into(),
                "0".into(),
                "-i".into(),
                graph.path.display().to_string(),
                "-map".into(),
                format!("0:{stream_idx}"),
                "-vn".into(),
                "-sn".into(),
                "-dn".into(),
                "-af".into(),
                filter_chain,
                "-c:a".into(),
                ff_codec.into(),
            ];
            append_audio_encoding_flags(
                &mut args,
                aspec.target_codec,
                aspec.bitrate_kbps.or(default_bitrate_kbps),
                target_channels,
                if has_aresample_in_chain {
                    None
                } else {
                    aspec.sample_rate_hz
                },
            );
            args.push(out_part.display().to_string());

            let n_enc = format!("audio_speed_transcode_op{op_idx}");
            let scaled_hint_ms = match (graph.duration_ms, recal_opt) {
                (Some(d), Some(recal)) => Some(scale_duration_ms(d, recal)),
                (Some(d), None) if factor.is_finite() && factor > 0.0 => {
                    Some(((d as f64) / factor).round().max(1.0) as u64)
                }
                (d, _) => d,
            };
            self.nodes.push(ExecutableNode {
                id: n_enc.clone(),
                label: format!(
                    "Transcode audio + FPS/speed ({factor:.5}x, libsoxr/rubberband) -> {:?} (ffmpeg)",
                    aspec.target_codec
                ),
                tool: ToolKind::Ffmpeg,
                resource: NodeResource::CpuIo,
                program: ffmpeg_bin,
                args,
                working_dir: None,
                pipe_producer: None,
                depends_on: Vec::new(),
                expected_outputs: vec![out_path.clone()],
                atomic_commits: vec![(out_part, out_path.clone())],
                duration_hint_ms: scaled_hint_ms,
            });

            Ok((out_path, vec![n_enc], codec_hint))
        } else {
            let mut args = vec![
                "-nostdin".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "warning".into(),
                "-stats".into(),
                "-y".into(),
                "-threads".into(),
                "0".into(),
                "-i".into(),
                graph.path.display().to_string(),
                "-map".into(),
                format!("0:{stream_idx}"),
                "-vn".into(),
                "-sn".into(),
                "-dn".into(),
                "-c:a".into(),
                ff_codec.into(),
            ];
            append_audio_encoding_flags(
                &mut args,
                aspec.target_codec,
                aspec.bitrate_kbps.or(default_bitrate_kbps),
                target_channels,
                aspec.sample_rate_hz,
            );
            args.push(out_part.display().to_string());

            let n_enc = format!("audio_transcode_op{op_idx}");
            self.nodes.push(ExecutableNode {
                id: n_enc.clone(),
                label: format!(
                    "Transcode audio track #{} -> {:?} (ffmpeg)",
                    track.index, aspec.target_codec
                ),
                tool: ToolKind::Ffmpeg,
                resource: NodeResource::CpuIo,
                program: ffmpeg_bin,
                args,
                working_dir: None,
                pipe_producer: None,
                depends_on: Vec::new(),
                expected_outputs: vec![out_path.clone()],
                atomic_commits: vec![(out_part, out_path.clone())],
                duration_hint_ms: graph.duration_ms,
            });

            Ok((out_path, vec![n_enc], codec_hint))
        }
    }

    fn plan_extract_audio_core(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        graph: &MediaGraph,
        track: &Track,
        is_demux_mode: bool,
    ) -> Result<(PathBuf, Vec<String>, String), PlanError> {
        let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
        let stream_idx = track.ffprobe_stream_index.unwrap_or(track.index);
        let codec_low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();

        let (ext, bsf, fmt, codec_hint) = if codec_low.contains("dts") {
            ("dts", Some("dca_core"), "dts", "A_DTS".to_string())
        } else if codec_low.contains("truehd") || codec_low.contains("mlp") {
            ("thd", Some("truehd_core"), "truehd", "A_TRUEHD".to_string())
        } else {
            let e = elementary_extension_for_track(track);
            (e, None, e, track.codec_id.clone())
        };

        let out_path = if is_demux_mode {
            self.demux_target_path(op, track, ext)
        } else {
            self.workspace.join(format!("audio_core_op{op_idx}.{ext}"))
        };
        let out_part = ScratchManager::part_path_preserving_ext(&out_path);

        let mut args = vec![
            "-nostdin".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "warning".into(),
            "-stats".into(),
            "-y".into(),
            "-threads".into(),
            "0".into(),
            "-i".into(),
            graph.path.display().to_string(),
            "-map".into(),
            format!("0:{stream_idx}"),
            "-vn".into(),
            "-sn".into(),
            "-dn".into(),
            "-c:a".into(),
            "copy".into(),
        ];
        if let Some(filter) = bsf {
            args.extend(["-bsf:a".into(), filter.into()]);
        }
        args.extend(["-f".into(), fmt.into(), out_part.display().to_string()]);

        let n_id = format!("extract_audio_core_op{op_idx}");
        self.nodes.push(ExecutableNode {
            id: n_id.clone(),
            label: format!("Extract audio core track #{} (ffmpeg)", track.index),
            tool: ToolKind::Ffmpeg,
            resource: NodeResource::CpuIo,
            program: ffmpeg_bin,
            args,
            working_dir: None,
                pipe_producer: None,
            depends_on: Vec::new(),
            expected_outputs: vec![out_path.clone()],
            atomic_commits: vec![(out_part, out_path.clone())],
            duration_hint_ms: graph.duration_ms,
        });

        Ok((out_path, vec![n_id], codec_hint))
    }

    fn plan_subtitle_retime(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        track: &Track,
        recal: InputSpeedRecalibration,
        is_demux_mode: bool,
    ) -> Result<(PathBuf, Vec<String>, String), PlanError> {
        let seconv_bin = self.tool(ToolKind::SubtitleEdit)?;
        let (ext, se_fmt, codec_hint) = match &track.details {
            TrackDetails::Subtitle(s) if s.format == SubtitleFormat::Ass => {
                ("ass", "AdvancedSubStationAlpha", "S_TEXT/ASS".to_string())
            }
            TrackDetails::Subtitle(s) if s.format == SubtitleFormat::WebVtt => {
                ("vtt", "WebVTT", "S_TEXT/WEBVTT".to_string())
            }
            _ => ("srt", "SubRip", "S_TEXT/UTF8".to_string()),
        };

        let retime_stage_dir = self.workspace.join(format!("sub_retime_op{op_idx}"));
        let src_ext = elementary_extension_for_track(track);
        let staged_input = retime_stage_dir.join(format!("sub_op{op_idx}.{src_ext}"));
        let (demux_dep, extracted_path) = self.ensure_raw_extracted(
            op.source_input_index,
            op.source_track_index,
            Some(staged_input),
        )?;

        let out_stage_dir = retime_stage_dir.join("out");
        let seconv_produced = out_stage_dir.join(format!("sub_op{op_idx}.{ext}"));
        let final_out = if is_demux_mode {
            self.demux_target_path(op, track, ext)
        } else {
            self.workspace.join(format!("sub_retimed_op{op_idx}.{ext}"))
        };

        let speed_pct = recal.speed_factor * 100.0;
        let args = vec![
            extracted_path.display().to_string(),
            se_fmt.into(),
            format!("--change-speed:{speed_pct:.6}"),
            format!("--output-folder:{}", out_stage_dir.display()),
            "--overwrite".into(),
            "--no-language-suffix".into(),
        ];

        let n_retime = format!("subtitle_retime_op{op_idx}");
        self.nodes.push(ExecutableNode {
            id: n_retime.clone(),
            label: format!(
                "Retime subtitle track #{} ({:.3}x) -> .{ext} (seconv)",
                track.index, recal.speed_factor
            ),
            tool: ToolKind::SubtitleEdit,
            resource: NodeResource::CpuIo,
            program: seconv_bin,
            args,
            working_dir: None,
            pipe_producer: None,
            depends_on: demux_dep.into_iter().collect(),
            expected_outputs: vec![final_out.clone()],
            atomic_commits: vec![(seconv_produced, final_out.clone())],
            duration_hint_ms: None,
        });

        Ok((final_out, vec![n_retime], codec_hint))
    }

    fn plan_subtitle_ocr(
        &mut self,
        op_idx: usize,
        op: &TrackOperation,
        track: &Track,
        ocr: &SubtitleOcrSpec,
        is_demux_mode: bool,
        recal_opt: Option<InputSpeedRecalibration>,
    ) -> Result<(PathBuf, Vec<String>, String), PlanError> {
        let (ext, se_fmt, codec_hint) = match ocr.target_format {
            TargetSubtitleFormat::Srt => ("srt", "SubRip", "S_TEXT/UTF8".to_string()),
            TargetSubtitleFormat::Ass => ("ass", "AdvancedSubStationAlpha", "S_TEXT/ASS".to_string()),
            TargetSubtitleFormat::WebVtt => ("vtt", "WebVTT", "S_TEXT/WEBVTT".to_string()),
            TargetSubtitleFormat::Sup => ("sup", "bluraysup", "S_HDMV/PGS".to_string()),
            TargetSubtitleFormat::VobSub => ("sub", "vobsub", "S_VOBSUB".to_string()),
        };

        // Extract into a dedicated scratch subfolder and write outputs into `out/`
        // so same-extension conversions never clobber the staged input file.
        let ocr_stage_dir = self.workspace.join(format!("ocr_op{op_idx}"));
        let out_stage_dir = ocr_stage_dir.join("out");
        let src_ext = elementary_extension_for_track(track);
        let staged_input = ocr_stage_dir.join(format!("sub_op{op_idx}.{src_ext}"));

        let (demux_dep, extracted_path) = self.ensure_raw_extracted(
            op.source_input_index,
            op.source_track_index,
            Some(staged_input),
        )?;

        let is_vobsub_src = matches!(
            &track.details,
            TrackDetails::Subtitle(s) if s.format == SubtitleFormat::VobSub
        );
        let is_graphical = matches!(
            &track.details,
            TrackDetails::Subtitle(s) if s.is_graphical
        );
        let target_is_graphical = ocr.target_format.is_graphical();
        let needs_ocr = is_graphical && !target_is_graphical;

        // Subtitle bitmap decoders require the .idx index file to decode VobSub streams (.sub + .idx).
        let ocr_input = if is_vobsub_src {
            extracted_path.with_extension("idx")
        } else {
            extracted_path
        };

        let resolved_lang = ocr
            .language
            .as_deref()
            .or(op.override_language.as_deref())
            .or(track.language.as_deref())
            .and_then(normalize_ocr_language_code);

        let final_primary = if is_demux_mode {
            self.demux_target_path(op, track, ext)
        } else {
            self.workspace.join(format!("sub_conv_op{op_idx}.{ext}"))
        };

        let dict_dir = crate::toolchain::resolve_se_dictionaries_dir(self.tool_paths);

        if needs_ocr {
            let (python_bin, ocr_script) =
                crate::toolchain::resolve_ocr_python_and_script(self.tool_paths).ok_or_else(|| {
                    PlanError::InvalidOperation(
                        "Local OCR runner (`tools/vs/python.exe` + `tools/ocr/nexmux_ocr.py`) not found in toolchain."
                            .to_string(),
                    )
                })?;

            let needs_post_process = ocr.fix_common_errors
                || ocr.target_format != TargetSubtitleFormat::Srt
                || recal_opt.is_some();

            let raw_srt_path = if needs_post_process {
                ocr_stage_dir.join(format!("raw_ocr_op{op_idx}.srt"))
            } else {
                final_primary.clone()
            };

            let mut ocr_args = vec![
                ocr_script.display().to_string(),
                "--input".into(),
                ocr_input.display().to_string(),
                "--output".into(),
                raw_srt_path.display().to_string(),
            ];

            let (engine_arg, engine_label, node_tool, node_resource, isolate_colors) =
                match ocr.engine {
                    OcrEngineKind::PaddleOcr => {
                        let models_dir =
                            crate::toolchain::resolve_paddle_models_dir(self.tool_paths)
                            .ok_or_else(|| {
                                PlanError::InvalidOperation(
                                    "Bundled PaddleOCR PP-OCRv5 models (`tools/ocr/models`) not found."
                                        .to_string(),
                                )
                            })?;
                        let provider = match ocr.paddle.execution_provider {
                            PaddleExecutionProvider::Auto => "auto",
                            PaddleExecutionProvider::DirectMl => "directml",
                            PaddleExecutionProvider::Cpu => "cpu",
                        };
                        ocr_args.extend([
                            "--engine".into(),
                            "paddle".into(),
                            "--paddle-models-dir".into(),
                            models_dir.display().to_string(),
                            "--paddle-provider".into(),
                            provider.into(),
                            "--det-thresh".into(),
                            format!("{:.2}", ocr.paddle.det_db_thresh.clamp(0.10, 0.60)),
                            "--min-conf".into(),
                            format!("{:.2}", ocr.paddle.min_confidence.clamp(0.50, 0.95)),
                        ]);
                        (
                            "paddle",
                            "PaddleOCR",
                            ToolKind::SubtitleEdit,
                            NodeResource::CpuIo,
                            ocr.paddle.isolate_colors,
                        )
                    }
                    OcrEngineKind::Tesseract => {
                        let tess_bin = self.tool(ToolKind::Tesseract)?;
                        let tess_root = tess_bin.parent().ok_or_else(|| {
                            PlanError::InvalidOperation(
                                "Unable to resolve Tesseract root directory.".to_string(),
                            )
                        })?;
                        let preferred_dir = match ocr.tesseract.model_profile {
                            TesseractModelProfile::Best => tess_root.join("tessdata_best"),
                            TesseractModelProfile::Fast => tess_root.join("tessdata_fast"),
                        };
                        let tessdata_dir = if preferred_dir.is_dir() {
                            preferred_dir
                        } else if tess_root.join("tessdata_fast").is_dir() {
                            tess_root.join("tessdata_fast")
                        } else if tess_root.join("tessdata_best").is_dir() {
                            tess_root.join("tessdata_best")
                        } else if tess_root.join("tessdata").is_dir() {
                            tess_root.join("tessdata")
                        } else {
                            return Err(PlanError::InvalidOperation(
                                "Tesseract traineddata directory (`tessdata_fast`) not found."
                                    .to_string(),
                            ));
                        };
                        ocr_args.extend([
                            "--engine".into(),
                            "tesseract".into(),
                            "--tesseract-bin".into(),
                            tess_bin.display().to_string(),
                            "--tessdata-dir".into(),
                            tessdata_dir.display().to_string(),
                        ]);
                        if let Some(psm) = ocr.tesseract.psm {
                            ocr_args.extend(["--psm".into(), psm.to_string()]);
                        }
                        (
                            "tesseract",
                            "Tesseract 5",
                            ToolKind::Tesseract,
                            NodeResource::CpuIo,
                            ocr.tesseract.isolate_colors,
                        )
                    }
                    OcrEngineKind::VisionLlm => {
                        if !crate::toolchain::is_vision_llm_addon_installed() {
                            return Err(PlanError::InvalidOperation(
                                "Optional local Vision-LLM OCR add-on (GLM-OCR 0.9B Q8_0) is not installed."
                                    .to_string(),
                            ));
                        }
                        let vlm_dir =
                            nexusmuxer_win32::vision_llm_addon_dir().ok_or_else(|| {
                                PlanError::InvalidOperation(
                                    "Unable to resolve local Vision-LLM add-on directory."
                                        .to_string(),
                                )
                            })?;
                        let accel = match ocr.vision_llm.acceleration {
                            VisionLlmAcceleration::Auto => "auto",
                            VisionLlmAcceleration::Vulkan => "vulkan",
                            VisionLlmAcceleration::Cpu => "cpu",
                        };
                        let resource = if matches!(
                            ocr.vision_llm.acceleration,
                            VisionLlmAcceleration::Cpu
                        ) {
                            NodeResource::CpuIo
                        } else {
                            NodeResource::Gpu
                        };
                        ocr_args.extend([
                            "--engine".into(),
                            "vision_llm".into(),
                            "--vlm-dir".into(),
                            vlm_dir.display().to_string(),
                            "--vlm-accel".into(),
                            accel.into(),
                            "--vlm-temp".into(),
                            format!("{:.2}", ocr.vision_llm.temperature.clamp(0.0, 0.5)),
                        ]);
                        if let Some(prompt) = ocr
                            .vision_llm
                            .custom_prompt
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            ocr_args.extend(["--vlm-prompt".into(), prompt.to_string()]);
                        }
                        (
                            "vision_llm",
                            "Vision-LLM",
                            ToolKind::SubtitleEdit,
                            resource,
                            ocr.vision_llm.isolate_colors,
                        )
                    }
                };
            let _ = engine_arg;

            ocr_args.extend([
                "--lang".into(),
                resolved_lang.clone().unwrap_or_else(|| "eng".into()),
                if isolate_colors {
                    "--isolate-colors".into()
                } else {
                    "--no-isolate-colors".into()
                },
            ]);
            if ocr.auto_detect_assa_alignment && ocr.target_format == TargetSubtitleFormat::Ass {
                ocr_args.push("--auto-assa-alignment".into());
            }

            let n_ocr = format!("subtitle_ocr_op{op_idx}");
            self.nodes.push(ExecutableNode {
                id: n_ocr.clone(),
                label: format!(
                    "OCR subtitle track #{} ({engine_label}) -> .srt",
                    track.index
                ),
                tool: node_tool,
                resource: node_resource,
                program: python_bin,
                args: ocr_args,
                working_dir: None,
                pipe_producer: None,
                depends_on: demux_dep.into_iter().collect(),
                expected_outputs: vec![raw_srt_path.clone()],
                atomic_commits: Vec::new(),
                duration_hint_ms: None,
            });

            if !needs_post_process {
                return Ok((final_primary, vec![n_ocr], codec_hint));
            }

            let seconv_bin = self.tool(ToolKind::SubtitleEdit)?;
            let seconv_produced = out_stage_dir.join(format!("raw_ocr_op{op_idx}.{ext}"));
            let mut post_args = vec![
                raw_srt_path.display().to_string(),
                se_fmt.into(),
                format!("--output-folder:{}", out_stage_dir.display()),
                "--overwrite".into(),
                "--no-language-suffix".into(),
            ];
            if ocr.fix_common_errors {
                post_args.push("--fix-common-errors".into());
                if let Some(lang) = &resolved_lang {
                    post_args.push(format!("--fce-language:{lang}"));
                }
                if let Some(dd) = &dict_dir {
                    post_args.push(format!("--dictionary-folder:{}", dd.display()));
                }
            }
            if let Some(recal) = recal_opt {
                post_args.push(format!("--change-speed:{:.6}", recal.speed_factor * 100.0));
            }

            let n_post = format!("subtitle_post_op{op_idx}");
            self.nodes.push(ExecutableNode {
                id: n_post.clone(),
                label: format!(
                    "Post-process subtitle track #{} -> {:?} (seconv)",
                    track.index, ocr.target_format
                ),
                tool: ToolKind::SubtitleEdit,
                resource: NodeResource::CpuIo,
                program: seconv_bin,
                args: post_args,
                working_dir: None,
                pipe_producer: None,
                depends_on: vec![n_ocr],
                expected_outputs: vec![final_primary.clone()],
                atomic_commits: vec![(seconv_produced, final_primary.clone())],
                duration_hint_ms: None,
            });

            return Ok((final_primary, vec![n_post], codec_hint));
        }

        // Non-OCR path: text->text, text->graphical, or graphical->graphical via seconv.exe
        let seconv_bin = self.tool(ToolKind::SubtitleEdit)?;
        let seconv_produced = out_stage_dir.join(format!("sub_op{op_idx}.{ext}"));
        let mut args = vec![
            ocr_input.display().to_string(),
            se_fmt.into(),
            format!("--output-folder:{}", out_stage_dir.display()),
            "--overwrite".into(),
            "--no-language-suffix".into(),
        ];

        if !is_graphical && target_is_graphical {
            // Text -> bitmap rendering requires an explicit canvas resolution.
            let ref_video = self
                .graphs
                .get(op.source_input_index)
                .and_then(|g| {
                    g.tracks.iter().find_map(|t| match &t.details {
                        TrackDetails::Video(v) => Some(v),
                        _ => None,
                    })
                })
                .or_else(|| {
                    self.graphs.iter().find_map(|g| {
                        g.tracks.iter().find_map(|t| match &t.details {
                            TrackDetails::Video(v) => Some(v),
                            _ => None,
                        })
                    })
                });
            let (rw, rh) = match ocr.target_format {
                TargetSubtitleFormat::Sup => match ref_video {
                    Some(v) if v.width > 0 && v.height > 0 => {
                        if v.width >= 1920 || v.height >= 1080 {
                            (1920, 1080)
                        } else {
                            (v.width, v.height)
                        }
                    }
                    _ => (1920, 1080),
                },
                TargetSubtitleFormat::VobSub => {
                    let is_ntsc = ref_video
                        .and_then(|v| v.frame_rate)
                        .is_some_and(|r| {
                            if r.den == 0 {
                                return false;
                            }
                            let fps = r.num as f64 / r.den as f64;
                            (fps - 23.976).abs() < 0.05
                                || (fps - 29.97).abs() < 0.05
                                || (fps - 59.94).abs() < 0.05
                        });
                    if is_ntsc { (720, 480) } else { (720, 576) }
                }
                _ => (1920, 1080),
            };
            args.push(format!("--resolution:{rw}x{rh}"));
        }

        if ocr.fix_common_errors && !target_is_graphical {
            args.push("--fix-common-errors".into());
            if let Some(lang) = &resolved_lang {
                args.push(format!("--fce-language:{lang}"));
            }
            if let Some(dd) = &dict_dir {
                args.push(format!("--dictionary-folder:{}", dd.display()));
            }
        }
        if let Some(recal) = recal_opt {
            args.push(format!("--change-speed:{:.6}", recal.speed_factor * 100.0));
        }

        let (expected_outputs, atomic_commits, mux_input_path) =
            if ocr.target_format == TargetSubtitleFormat::VobSub {
                let seconv_idx = seconv_produced.with_extension("idx");
                let final_idx = final_primary.with_extension("idx");
                (
                    vec![final_primary.clone(), final_idx.clone()],
                    vec![
                        (seconv_produced, final_primary.clone()),
                        (seconv_idx, final_idx.clone()),
                    ],
                    if is_demux_mode {
                        final_primary
                    } else {
                        final_idx
                    },
                )
            } else {
                (
                    vec![final_primary.clone()],
                    vec![(seconv_produced, final_primary.clone())],
                    final_primary,
                )
            };

        let n_conv = format!("subtitle_ocr_op{op_idx}");
        self.nodes.push(ExecutableNode {
            id: n_conv.clone(),
            label: format!(
                "Convert subtitle track #{} -> {:?} (seconv)",
                track.index, ocr.target_format
            ),
            tool: ToolKind::SubtitleEdit,
            resource: NodeResource::CpuIo,
            program: seconv_bin,
            args,
            working_dir: None,
            pipe_producer: None,
            depends_on: demux_dep.into_iter().collect(),
            expected_outputs,
            atomic_commits,
            duration_hint_ms: None,
        });

        Ok((mux_input_path, vec![n_conv], codec_hint))
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_mkvmerge_mux(
        &mut self,
        output_path: &Path,
        is_webm: bool,
        title: Option<&str>,
        keep_chapters: bool,
        keep_attachments: bool,
        external_chapters_input: Option<usize>,
        has_explicit_chapter_op: bool,
        has_explicit_attachment_op: bool,
        tracks: &[PreparedTrack],
    ) -> Result<(), PlanError> {
        let mkvmerge_bin = self.tool(ToolKind::MkvMerge)?;
        let out_part = ScratchManager::part_path_preserving_ext(output_path);

        let mut args = vec![
            "--ui-language".into(),
            "en".into(),
            "--normalize-language-ietf".into(),
            "canonical".into(),
            "-o".into(),
            out_part.display().to_string(),
        ];

        if is_webm {
            args.push("--webm".into());
        }
        if let Some(t) = title {
            args.extend(["--title".into(), t.to_string()]);
        }

        let mut all_deps = Vec::new();

        // Separate chapter & attachment tracks from media tracks so they never enter --video/--audio/--subtitles.
        let mut grouped_direct: BTreeMap<usize, Vec<&PreparedTrack>> = BTreeMap::new();
        let mut standalone_tracks: Vec<&PreparedTrack> = Vec::new();
        let mut chapter_tracks: Vec<&PreparedTrack> = Vec::new();
        let mut standalone_attachments: Vec<&PreparedTrack> = Vec::new();
        let mut direct_attachments_by_input: BTreeMap<usize, Vec<u64>> = BTreeMap::new();

        for pt in tracks {
            for dep in &pt.depends_on {
                if !all_deps.contains(dep) {
                    all_deps.push(dep.clone());
                }
            }
            if pt.kind == TrackKind::Chapters {
                chapter_tracks.push(pt);
                continue;
            }
            if pt.kind == TrackKind::Attachment {
                if pt.standalone_file.is_some() {
                    standalone_attachments.push(pt);
                } else if let Some(aid) = pt.original_container_tid {
                    direct_attachments_by_input
                        .entry(pt.source_input_index)
                        .or_default()
                        .push(aid);
                }
                continue;
            }
            if pt.is_copy_from_source && pt.standalone_file.is_none() {
                grouped_direct
                    .entry(pt.source_input_index)
                    .or_default()
                    .push(pt);
            } else {
                standalone_tracks.push(pt);
            }
        }

        let mut chapters_imported = false;
        let mut target_chapter_input: Option<(usize, i64)> = None;

        if let Some(chap_idx) = external_chapters_input {
            let chap_path = self
                .graphs
                .get(chap_idx)
                .ok_or(PlanError::InvalidInputIndex(chap_idx))?
                .path
                .clone();
            args.extend(["--chapters".into(), chap_path.display().to_string()]);
            chapters_imported = true;
        } else if has_explicit_chapter_op {
            if let Some(ch_pt) = chapter_tracks.first() {
                if chapter_tracks.len() > 1 {
                    self.warnings.push(
                        "Matroska supports a single chapter track; only the first selected chapter track will be imported."
                            .into(),
                    );
                }
                if let Some(chap_file) = &ch_pt.standalone_file {
                    if let Some(lang) = &ch_pt.language {
                        args.extend(["--chapter-language".into(), lang.clone()]);
                    }
                    let ch_recal = self
                        .input_recalibrations
                        .get(&ch_pt.source_input_index)
                        .copied();
                    append_mkvmerge_chapter_sync(
                        &mut args,
                        ch_pt.delay_ms.unwrap_or(0),
                        ch_recal,
                    );
                    args.extend(["--chapters".into(), chap_file.display().to_string()]);
                    chapters_imported = true;
                } else {
                    target_chapter_input = Some((ch_pt.source_input_index, ch_pt.delay_ms.unwrap_or(0)));
                }
            } else {
                // User explicitly dropped all chapter tracks.
                chapters_imported = true;
            }
        }

        // Attach standalone extracted attachments/cover art (e.g. from MP4 sources)
        for att in &standalone_attachments {
            let Some(file) = &att.standalone_file else {
                continue;
            };
            if let Some(name) = &att.attachment_file_name {
                args.extend(["--attachment-name".into(), name.clone()]);
            }
            if let Some(mime) = &att.attachment_mime_type {
                args.extend(["--attachment-mime-type".into(), mime.clone()]);
            }
            args.extend(["--attach-file".into(), file.display().to_string()]);
        }

        // First, standalone/processed files (e.g. DV 8.1 video or transcoded audio)
        for pt in &standalone_tracks {
            let Some(file) = &pt.standalone_file else {
                continue;
            };
            append_mkvmerge_track_flags(&mut args, 0, pt);
            args.push(file.display().to_string());
        }

        // Then original container inputs with granular selection of copied tracks only
        let mut attachments_imported = false;

        for (input_idx, group) in &grouped_direct {
            let graph = &self.graphs[*input_idx];
            let mut v_ids = Vec::new();
            let mut a_ids = Vec::new();
            let mut s_ids = Vec::new();

            for pt in group {
                let tid = pt.original_container_tid.unwrap_or(0);
                match pt.kind {
                    TrackKind::Video => v_ids.push(tid.to_string()),
                    TrackKind::Audio => a_ids.push(tid.to_string()),
                    TrackKind::Subtitle => s_ids.push(tid.to_string()),
                    TrackKind::Chapters | TrackKind::Attachment => continue,
                }
                append_mkvmerge_track_flags(&mut args, tid, pt);
            }

            if v_ids.is_empty() {
                args.push("--no-video".into());
            } else {
                args.extend(["--video-tracks".into(), v_ids.join(",")]);
            }
            if a_ids.is_empty() {
                args.push("--no-audio".into());
            } else {
                args.extend(["--audio-tracks".into(), a_ids.join(",")]);
            }
            if s_ids.is_empty() {
                args.push("--no-subtitles".into());
            } else {
                args.extend(["--subtitle-tracks".into(), s_ids.join(",")]);
            }

            if let Some((target_idx, delay_ms)) = target_chapter_input {
                if !chapters_imported && *input_idx == target_idx {
                    let ch_recal = self.input_recalibrations.get(input_idx).copied();
                    append_mkvmerge_chapter_sync(&mut args, delay_ms, ch_recal);
                    chapters_imported = true;
                } else {
                    args.push("--no-chapters".into());
                }
            } else if keep_chapters && !chapters_imported && !graph.chapters.is_empty() {
                let ch_recal = self.input_recalibrations.get(input_idx).copied();
                append_mkvmerge_chapter_sync(&mut args, 0, ch_recal);
                chapters_imported = true;
            } else {
                args.push("--no-chapters".into());
            }

            if has_explicit_attachment_op {
                if let Some(att_ids) = direct_attachments_by_input.remove(input_idx) {
                    if !att_ids.is_empty() {
                        let id_list = att_ids
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(",");
                        args.extend(["--attachments".into(), id_list]);
                        attachments_imported = true;
                    } else {
                        args.push("--no-attachments".into());
                    }
                } else {
                    args.push("--no-attachments".into());
                }
            } else if keep_attachments && !attachments_imported && graph.attachments_count > 0 {
                attachments_imported = true;
            } else {
                args.push("--no-attachments".into());
            }

            args.push(graph.path.display().to_string());
        }

        // Remaining inputs with explicitly selected MKV attachments whose media tracks were not directly copied
        if has_explicit_attachment_op {
            for (input_idx, att_ids) in direct_attachments_by_input {
                if att_ids.is_empty() {
                    continue;
                }
                if let Some(att_graph) = self.graphs.get(input_idx) {
                    if att_graph.container.is_container() {
                        let id_list = att_ids
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(",");
                        args.extend([
                            "--no-video".into(),
                            "--no-audio".into(),
                            "--no-subtitles".into(),
                            "--no-chapters".into(),
                            "--attachments".into(),
                            id_list,
                            att_graph.path.display().to_string(),
                        ]);
                        attachments_imported = true;
                    }
                }
            }
        }

        // If the selected explicit chapter track came from an input with no direct-copied media tracks,
        // import only its chapters here.
        if let Some((target_idx, delay_ms)) = target_chapter_input {
            if !chapters_imported {
                if let Some(ch_graph) = self.graphs.get(target_idx) {
                    if ch_graph.container.is_container() {
                        args.extend([
                            "--no-video".into(),
                            "--no-audio".into(),
                            "--no-subtitles".into(),
                            "--no-attachments".into(),
                        ]);
                        let ch_recal = self.input_recalibrations.get(&target_idx).copied();
                        append_mkvmerge_chapter_sync(&mut args, delay_ms, ch_recal);
                        args.push(ch_graph.path.display().to_string());
                        chapters_imported = true;
                    }
                }
            }
        }

        // If no track was copied directly from the first input, but the user still wants
        // chapters or attachments from input #0 (legacy behavior), import them without its tracks.
        if let Some(g0) = self.graphs.first() {
            let need_ch = !has_explicit_chapter_op
                && keep_chapters
                && !chapters_imported
                && !g0.chapters.is_empty();
            let need_att = !has_explicit_attachment_op
                && keep_attachments
                && !attachments_imported
                && g0.attachments_count > 0;
            if (need_ch || need_att) && g0.container.is_container() {
                args.extend([
                    "--no-video".into(),
                    "--no-audio".into(),
                    "--no-subtitles".into(),
                ]);
                if !need_ch {
                    args.push("--no-chapters".into());
                } else {
                    let ch_recal = self.input_recalibrations.get(&0).copied();
                    append_mkvmerge_chapter_sync(&mut args, 0, ch_recal);
                }
                if !need_att {
                    args.push("--no-attachments".into());
                }
                args.push(g0.path.display().to_string());
            }
        }

        let duration_hint = self.graphs.first().and_then(|g| g.duration_ms);
        self.nodes.push(ExecutableNode {
            id: "mux_mkv_final".into(),
            label: if is_webm {
                "Final WebM mux (mkvmerge)".into()
            } else {
                "Final Matroska MKV mux (mkvmerge)".into()
            },
            tool: ToolKind::MkvMerge,
            resource: NodeResource::CpuIo,
            program: mkvmerge_bin,
            args,
            working_dir: None,
            pipe_producer: None,
            depends_on: all_deps,
            expected_outputs: vec![output_path.to_path_buf()],
            atomic_commits: vec![(out_part, output_path.to_path_buf())],
            duration_hint_ms: duration_hint,
        });

        Ok(())
    }

    /// Single-pass direct container remux for MP4/MOV outputs via FFmpeg.
    /// Avoids stripping MPEG-TS/MKV sources to raw Annex-B elementary streams, preserving
    /// PTS/DTS/CTTS timestamps, Open-GOP CRA sync entries, and A/V sync (and `dvcC`/`dvvC`
    /// configuration boxes for eligible Dolby Vision Profile 5/8.x container-to-container copy).
    #[allow(clippy::too_many_arguments)]
    fn plan_ffmpeg_mp4_mux(
        &mut self,
        output_path: &Path,
        is_mov: bool,
        title: Option<&str>,
        keep_chapters: bool,
        external_chapters_input: Option<usize>,
        has_explicit_chapter_op: bool,
        mp4_faststart: bool,
        is_dv_fast_remux: bool,
        tracks: &[PreparedTrack],
    ) -> Result<(), PlanError> {
        let ffmpeg_bin = self.tool(ToolKind::Ffmpeg)?;
        let out_part = ScratchManager::part_path_preserving_ext(output_path);

        let mut all_deps = Vec::new();
        let mut media_tracks: Vec<&PreparedTrack> = Vec::new();
        let mut chapter_tracks: Vec<&PreparedTrack> = Vec::new();

        for pt in tracks {
            for dep in &pt.depends_on {
                if !all_deps.contains(dep) {
                    all_deps.push(dep.clone());
                }
            }
            if pt.kind == TrackKind::Chapters {
                chapter_tracks.push(pt);
            } else {
                media_tracks.push(pt);
            }
        }

        let mut args = vec![
            "-nostdin".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "warning".into(),
            "-stats".into(),
            "-y".into(),
            "-threads".into(),
            "0".into(),
        ];

        // Deduplicated FFmpeg input registration keyed by (path, delay_ms, is_raw_video, fps).
        type InputKey = (PathBuf, i64, bool, Option<(u32, u32)>);
        let mut input_map: HashMap<InputKey, usize> = HashMap::new();
        let mut path_zero_delay_input: HashMap<PathBuf, usize> = HashMap::new();
        let mut next_ff_in = 0usize;
        let mut resolved_media: Vec<(&PreparedTrack, usize)> = Vec::new();

        for pt in &media_tracks {
            let src_graph = &self.graphs[pt.source_input_index];
            let src_path = pt
                .standalone_file
                .as_ref()
                .unwrap_or(&src_graph.path)
                .clone();
            let delay_ms = pt.delay_ms.unwrap_or(0);
            let ext_low = src_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let is_raw_video = pt.kind == TrackKind::Video
                && matches!(ext_low.as_str(), "hevc" | "h265" | "265" | "h264" | "264" | "avc");
            let is_mpeg_stream = pt.standalone_file.is_none()
                && matches!(
                    src_graph.container,
                    ContainerFormat::MpegTs | ContainerFormat::M2ts | ContainerFormat::MpegPs
                );
            let sane_fps = if is_raw_video {
                pt.frame_rate
                    .filter(|&r| crate::inspector::is_sane_video_fps(r))
                    .map(|r| (r.num, r.den))
            } else {
                None
            };

            let key: InputKey = (src_path.clone(), delay_ms, is_raw_video, sane_fps);
            let ff_in_idx = if let Some(&idx) = input_map.get(&key) {
                idx
            } else {
                let idx = next_ff_in;
                next_ff_in += 1;
                if is_mpeg_stream || is_raw_video {
                    args.extend(["-fflags".into(), "+genpts".into()]);
                }
                if let Some((num, den)) = sane_fps {
                    args.extend(["-r".into(), format!("{num}/{den}")]);
                }
                if delay_ms != 0 {
                    args.extend([
                        "-itsoffset".into(),
                        format!("{:.6}", delay_ms as f64 / 1000.0),
                    ]);
                }
                args.extend(["-i".into(), src_path.display().to_string()]);
                input_map.insert(key, idx);
                if delay_ms == 0 {
                    path_zero_delay_input.entry(src_path).or_insert(idx);
                }
                idx
            };

            resolved_media.push((pt, ff_in_idx));
        }

        // Resolve chapters for FFmpeg MP4/MOV mux
        let mut map_chapters_arg: Option<String> = Some("-1".into());
        let resolved_chapter_graph: Option<(usize, &MediaGraph, i64)> =
            if let Some(chap_idx) = external_chapters_input {
                self.graphs.get(chap_idx).map(|g| (chap_idx, g, 0i64))
            } else if has_explicit_chapter_op {
                chapter_tracks.first().and_then(|ch_pt| {
                    self.graphs
                        .get(ch_pt.source_input_index)
                        .map(|g| (ch_pt.source_input_index, g, ch_pt.delay_ms.unwrap_or(0)))
                })
            } else if keep_chapters {
                self.graphs
                    .iter()
                    .enumerate()
                    .find(|(_, g)| !g.chapters.is_empty())
                    .map(|(idx, g)| (idx, g, 0i64))
            } else {
                None
            };

        if let Some((ch_input_idx, ch_graph, ch_delay_ms)) = resolved_chapter_graph {
            let ch_recal = self.input_recalibrations.get(&ch_input_idx).copied();
            let native_container = matches!(
                ch_graph.container,
                ContainerFormat::Matroska
                    | ContainerFormat::WebM
                    | ContainerFormat::Mp4
                    | ContainerFormat::Mov
                    | ContainerFormat::MpegTs
                    | ContainerFormat::M2ts
            );
            if ch_delay_ms == 0 && ch_recal.is_none() && native_container {
                if let Some(&existing_idx) = path_zero_delay_input.get(&ch_graph.path) {
                    map_chapters_arg = Some(existing_idx.to_string());
                } else {
                    let meta_idx = next_ff_in;
                    args.extend(["-i".into(), ch_graph.path.display().to_string()]);
                    map_chapters_arg = Some(meta_idx.to_string());
                }
            } else if !ch_graph.chapters.is_empty() {
                let ffmeta_path = self.workspace.join("chapters_ffmeta.txt");
                let scale_opt =
                    ch_recal.map(|r| r.duration_scale_num as f64 / r.duration_scale_den as f64);
                let content = format_ffmetadata_chapters(
                    &ch_graph.chapters,
                    ch_delay_ms,
                    ch_graph.duration_ms,
                    scale_opt,
                );
                self.prep_files.push(PreparedFile {
                    path: ffmeta_path.clone(),
                    content,
                });
                let meta_idx = next_ff_in;
                args.extend(["-i".into(), ffmeta_path.display().to_string()]);
                map_chapters_arg = Some(meta_idx.to_string());
            }
        }

        // Map tracks in exact user order
        let mut map_args: Vec<String> = Vec::new();
        let mut codec_args: Vec<String> = Vec::new();
        let mut v_out = 0usize;
        let mut a_out = 0usize;
        let mut s_out = 0usize;

        for (pt, ff_in_idx) in resolved_media {
            let src_graph = &self.graphs[pt.source_input_index];
            let codec_low = pt.codec_hint.to_ascii_lowercase();

            let map_spec = if pt.standalone_file.is_some() {
                match pt.kind {
                    TrackKind::Video => format!("{ff_in_idx}:v:0"),
                    TrackKind::Audio => format!("{ff_in_idx}:a:0"),
                    TrackKind::Subtitle => format!("{ff_in_idx}:s:0"),
                    TrackKind::Attachment if pt.attachment_is_cover_art => format!("{ff_in_idx}:0"),
                    TrackKind::Chapters | TrackKind::Attachment => continue,
                }
            } else {
                let stream_idx = pt.ffprobe_stream_index.unwrap_or(pt.source_track_index);
                format!("{ff_in_idx}:{stream_idx}")
            };

            let out_spec = match pt.kind {
                TrackKind::Attachment if pt.attachment_is_cover_art => {
                    let idx = v_out;
                    v_out += 1;
                    map_args.extend(["-map".into(), map_spec]);
                    codec_args.extend([format!("-c:v:{idx}"), "copy".into()]);
                    codec_args.extend([format!("-disposition:v:{idx}"), "attached_pic".into()]);
                    continue;
                }
                TrackKind::Attachment => continue,
                TrackKind::Video => {
                    let idx = v_out;
                    v_out += 1;
                    map_args.extend(["-map".into(), map_spec]);
                    codec_args.extend([format!("-c:v:{idx}"), "copy".into()]);
                    if codec_low.contains("hevc")
                        || codec_low.contains("h265")
                        || codec_low.contains("h.265")
                        || codec_low.contains("hev1")
                        || codec_low.contains("hvc1")
                        || codec_low.contains("dvhe")
                        || codec_low.contains("dvh1")
                    {
                        let dv_profile = src_graph
                            .tracks
                            .iter()
                            .find(|t| t.index == pt.source_track_index)
                            .and_then(|t| match &t.details {
                                TrackDetails::Video(v) => {
                                    v.hdr.dolby_vision.as_ref().map(|dv| dv.profile)
                                }
                                _ => None,
                            });
                        let video_tag = if pt.is_copy_from_source
                            && dv_profile == Some(DolbyVisionProfile::Profile5)
                        {
                            "dvh1"
                        } else {
                            "hvc1"
                        };
                        codec_args.extend([format!("-tag:v:{idx}"), video_tag.into()]);
                    }
                    format!("v:{idx}")
                }
                TrackKind::Audio => {
                    let idx = a_out;
                    a_out += 1;
                    map_args.extend(["-map".into(), map_spec]);
                    codec_args.extend([format!("-c:a:{idx}"), "copy".into()]);
                    let is_adts_source = pt
                        .standalone_file
                        .as_ref()
                        .and_then(|p| p.extension())
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("aac"))
                        || matches!(
                            src_graph.container,
                            ContainerFormat::MpegTs
                                | ContainerFormat::M2ts
                                | ContainerFormat::MpegPs
                                | ContainerFormat::RawAudio
                        );
                    if codec_low.contains("aac") && is_adts_source {
                        codec_args.extend([format!("-bsf:a:{idx}"), "aac_adtstoasc".into()]);
                    }
                    format!("a:{idx}")
                }
                TrackKind::Subtitle => {
                    let is_mp4_native = codec_low.contains("mov_text")
                        || codec_low.contains("tx3g")
                        || codec_low.contains("ttxt");
                    let is_text_sub = is_mp4_native
                        || codec_low.contains("srt")
                        || codec_low.contains("subrip")
                        || codec_low.contains("ass")
                        || codec_low.contains("ssa")
                        || codec_low.contains("vtt")
                        || codec_low.contains("webvtt")
                        || codec_low.contains("s_text");
                    if !is_text_sub {
                        self.warnings.push(format!(
                            "Skipping incompatible subtitle track #{} ({}) for MP4/MOV remux.",
                            pt.source_track_index, pt.codec_hint
                        ));
                        continue;
                    }
                    let idx = s_out;
                    s_out += 1;
                    map_args.extend(["-map".into(), map_spec]);
                    codec_args.extend([
                        format!("-c:s:{idx}"),
                        if is_mp4_native { "copy" } else { "mov_text" }.into(),
                    ]);
                    format!("s:{idx}")
                }
                TrackKind::Chapters => continue,
            };

            if let Some(lang) = &pt.language {
                let clean = crate::autonamer::bcp47_to_iso639_2(lang);
                if !clean.is_empty() && clean != "und" {
                    codec_args.extend([format!("-metadata:s:{out_spec}"), format!("language={clean}")]);
                }
            }
            if let Some(t) = &pt.title {
                let clean = t.trim();
                if !clean.is_empty() {
                    codec_args.extend([format!("-metadata:s:{out_spec}"), format!("title={clean}")]);
                    codec_args.extend([
                        format!("-metadata:s:{out_spec}"),
                        format!("handler_name={clean}"),
                    ]);
                }
            }
            if pt.is_default.is_some()
                || pt.is_forced.is_some()
                || !pt.flags_override.is_empty()
            {
                let mut flags = Vec::new();
                if pt.is_default == Some(true) {
                    flags.push("default");
                }
                if pt.is_forced == Some(true) {
                    flags.push("forced");
                }
                if pt.flags_override.commentary == Some(true) {
                    flags.push("comment");
                }
                if pt.flags_override.hearing_impaired == Some(true) {
                    flags.push("hearing_impaired");
                }
                if pt.flags_override.visual_impaired == Some(true) {
                    flags.push("visual_impaired");
                }
                if pt.flags_override.text_descriptions == Some(true) {
                    flags.push("descriptions");
                }
                if pt.flags_override.original == Some(true) {
                    flags.push("original");
                }
                let disp_val = if flags.is_empty() {
                    "0".to_string()
                } else {
                    flags.join("+")
                };
                codec_args.extend([format!("-disposition:{out_spec}"), disp_val]);
            }
        }

        args.extend(map_args);
        if let Some(mc) = map_chapters_arg {
            args.extend(["-map_chapters".into(), mc]);
        }
        args.extend(codec_args);

        if let Some(t) = title {
            let clean = t.trim();
            if !clean.is_empty() {
                args.extend(["-metadata".into(), format!("title={clean}")]);
            }
        }

        args.extend([
            "-avoid_negative_ts".into(),
            "make_zero".into(),
            "-max_muxing_queue_size".into(),
            "4096".into(),
            "-strict".into(),
            "-2".into(),
        ]);
        if mp4_faststart {
            args.extend(["-movflags".into(), "+faststart".into()]);
        }
        args.extend([
            "-f".into(),
            if is_mov { "mov" } else { "mp4" }.into(),
            out_part.display().to_string(),
        ]);

        let duration_hint = self.graphs.first().and_then(|g| g.duration_ms);
        self.nodes.push(ExecutableNode {
            id: "mux_mp4_final".into(),
            label: if is_dv_fast_remux {
                "Final MP4 Fast Remux â€” Dolby Vision (FFmpeg single-pass)".into()
            } else {
                "Final MP4/MOV remux (FFmpeg)".into()
            },
            tool: ToolKind::Ffmpeg,
            resource: NodeResource::CpuIo,
            program: ffmpeg_bin,
            args,
            working_dir: None,
            pipe_producer: None,
            depends_on: all_deps,
            expected_outputs: vec![output_path.to_path_buf()],
            atomic_commits: vec![(out_part, output_path.to_path_buf())],
            duration_hint_ms: duration_hint,
        });

        Ok(())
    }

    fn plan_mp4box_mux(
        &mut self,
        output_path: &Path,
        keep_chapters: bool,
        external_chapters_input: Option<usize>,
        has_explicit_chapter_op: bool,
        tracks: &[PreparedTrack],
    ) -> Result<(), PlanError> {
        let mp4box_bin = self.tool(ToolKind::Mp4Box)?;
        let out_part = ScratchManager::part_path_preserving_ext(output_path);

        let mp4box_tmp = if self.spec.scratch_dir.is_none() {
            out_part
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.workspace.clone())
        } else {
            self.workspace.clone()
        };
        let mut args = vec!["-tmp".into(), mp4box_tmp.display().to_string()];
        let mut all_deps = Vec::new();
        let mut chapter_tracks: Vec<&PreparedTrack> = Vec::new();
        let mut mp4box_cover_added = false;

        for pt in tracks {
            for dep in &pt.depends_on {
                if !all_deps.contains(dep) {
                    all_deps.push(dep.clone());
                }
            }
            if pt.kind == TrackKind::Chapters {
                chapter_tracks.push(pt);
                continue;
            }
            if pt.kind == TrackKind::Attachment {
                if pt.attachment_is_cover_art {
                    if let Some(file) = &pt.standalone_file {
                        if !mp4box_cover_added {
                            args.extend(["-itags".into(), format!("cover={}", file.display())]);
                            mp4box_cover_added = true;
                        } else {
                            self.warnings.push(
                                "MP4Box supports a single embedded cover art image; skipping extra cover art."
                                    .into(),
                            );
                        }
                    }
                }
                continue;
            }
            let Some(file) = &pt.standalone_file else {
                continue;
            };
            let mut spec_str = file.display().to_string();
            if pt.kind == TrackKind::Video {
                if let Some(r) = pt.frame_rate {
                    if crate::inspector::is_sane_video_fps(r) {
                        spec_str.push_str(&format!(":fps={}/{}", r.num, r.den));
                    }
                }
                let codec_low = pt.codec_hint.to_ascii_lowercase();
                if codec_low.contains("hevc")
                    || codec_low.contains("h265")
                    || codec_low.contains("h.265")
                    || codec_low.contains("avc")
                    || codec_low.contains("h264")
                    || codec_low.contains("h.264")
                {
                    // Force sync sample marking for Open-GOP CRA-only streams.
                    spec_str.push_str(":forcesync");
                }
            }
            if let Some(lang) = &pt.language {
                let iso = crate::autonamer::bcp47_to_iso639_2(lang);
                spec_str.push_str(&format!(":lang={iso}"));
            }
            if let Some(title) = &pt.title {
                let sanitized = title.replace(':', " -");
                spec_str.push_str(&format!(":name={sanitized}"));
            }
            if let Some(delay) = pt.delay_ms {
                if delay != 0 {
                    spec_str.push_str(&format!(":delay={delay}"));
                }
            }
            args.extend(["-add".into(), spec_str]);
        }

        let resolved_chapter_graph: Option<(usize, &MediaGraph, i64)> =
            if let Some(chap_idx) = external_chapters_input {
                self.graphs.get(chap_idx).map(|g| (chap_idx, g, 0i64))
            } else if has_explicit_chapter_op {
                chapter_tracks.first().and_then(|ch_pt| {
                    self.graphs
                        .get(ch_pt.source_input_index)
                        .map(|g| (ch_pt.source_input_index, g, ch_pt.delay_ms.unwrap_or(0)))
                })
            } else if keep_chapters {
                self.graphs
                    .iter()
                    .enumerate()
                    .find(|(_, g)| !g.chapters.is_empty())
                    .map(|(idx, g)| (idx, g, 0i64))
            } else {
                None
            };

        if let Some((ch_input_idx, ch_graph, ch_delay_ms)) = resolved_chapter_graph {
            if !ch_graph.chapters.is_empty() {
                let ogm_path = self.workspace.join("chapters_mp4box.txt");
                let scale_opt = self
                    .input_recalibrations
                    .get(&ch_input_idx)
                    .map(|r| r.duration_scale_num as f64 / r.duration_scale_den as f64);
                let ogm_content = format_ogm_chapters(&ch_graph.chapters, ch_delay_ms, scale_opt);
                self.prep_files.push(PreparedFile {
                    path: ogm_path.clone(),
                    content: ogm_content,
                });
                args.extend(["-chap".into(), ogm_path.display().to_string()]);
            }
        }

        args.extend(["-new".into(), out_part.display().to_string()]);

        let duration_hint = self.graphs.first().and_then(|g| g.duration_ms);
        self.nodes.push(ExecutableNode {
            id: "mux_mp4_final".into(),
            label: "Final MP4/MOV mux (MP4Box)".into(),
            tool: ToolKind::Mp4Box,
            resource: NodeResource::CpuIo,
            program: mp4box_bin,
            args,
            working_dir: None,
            pipe_producer: None,
            depends_on: all_deps,
            expected_outputs: vec![output_path.to_path_buf()],
            atomic_commits: vec![(out_part, output_path.to_path_buf())],
            duration_hint_ms: duration_hint,
        });

        Ok(())
    }

    fn plan_tsmuxer_mux(
        &mut self,
        output_path: &Path,
        is_m2ts: bool,
        is_bluray: bool,
        as_iso: bool,
        tracks: &[PreparedTrack],
    ) -> Result<(), PlanError> {
        let tsmuxer_bin = self.tool(ToolKind::TsMuxer)?;
        let meta_path = self.workspace.join("tsmuxer.meta");

        let mut muxopt = String::from("MUXOPT --no-pcr-on-video-pid --new-audio-pes --vbr --vbv-len=500");
        if is_bluray {
            muxopt.push_str(" --blu-ray-v3");
            if as_iso {
                muxopt.push_str(" --label=NEXUSMUXER");
            }
        } else if is_m2ts {
            muxopt.push_str(" --m2ts");
        }

        let mut lines = vec![muxopt];
        let mut all_deps = Vec::new();

        for pt in tracks {
            for dep in &pt.depends_on {
                if !all_deps.contains(dep) {
                    all_deps.push(dep.clone());
                }
            }
            if pt.kind == TrackKind::Chapters {
                self.warnings.push(
                    "Chapter track cannot be embedded into MPEG-TS/M2TS via tsMuxeR; skipping."
                        .into(),
                );
                continue;
            }
            if pt.kind == TrackKind::Attachment {
                self.warnings.push(
                    "Attachment/cover art cannot be embedded into MPEG-TS/M2TS via tsMuxeR; skipping."
                        .into(),
                );
                continue;
            }
            let ts_codec = map_tsmuxer_codec(pt.kind, &pt.codec_hint);
            let file_path = pt
                .standalone_file
                .as_ref()
                .unwrap_or(&self.graphs[pt.source_input_index].path);

            let mut params = Vec::new();
            if pt.standalone_file.is_none() {
                if let Some(tid) = pt.original_container_tid {
                    params.push(format!("track={}", tid + 1));
                }
            }
            if pt.kind == TrackKind::Video {
                if let Some(r) = pt.frame_rate {
                    params.push(format!("fps={:.3}", r.num as f64 / r.den as f64));
                }
                params.push("insertSEI".into());
                params.push("contSPS".into());
            }
            if let Some(lang) = &pt.language {
                let iso = crate::autonamer::bcp47_to_iso639_2(lang);
                params.push(format!("lang={iso}"));
            }
            if let Some(delay) = pt.delay_ms {
                if delay != 0 {
                    params.push(format!("timeshift={delay}ms"));
                }
            }

            let suffix = if params.is_empty() {
                String::new()
            } else {
                format!(", {}", params.join(", "))
            };
            lines.push(format!("{ts_codec}, \"{}\"{suffix}", file_path.display()));
        }

        self.prep_files.push(PreparedFile {
            path: meta_path.clone(),
            content: lines.join("\r\n") + "\r\n",
        });

        let (target_arg, commits) = if is_bluray && !as_iso {
            // BDMV folder: tsMuxeR writes directly into the destination directory
            (output_path.to_path_buf(), Vec::new())
        } else {
            let part = ScratchManager::part_path_preserving_ext(output_path);
            (part.clone(), vec![(part, output_path.to_path_buf())])
        };

        let duration_hint = self.graphs.first().and_then(|g| g.duration_ms);
        self.nodes.push(ExecutableNode {
            id: "mux_tsmuxer_final".into(),
            label: if is_bluray {
                "Export Blu-ray structure (tsMuxeR)".into()
            } else if is_m2ts {
                "Final M2TS mux (tsMuxeR)".into()
            } else {
                "Final Transport Stream TS mux (tsMuxeR)".into()
            },
            tool: ToolKind::TsMuxer,
            resource: NodeResource::CpuIo,
            program: tsmuxer_bin,
            args: vec![
                meta_path.display().to_string(),
                target_arg.display().to_string(),
            ],
            working_dir: None,
                pipe_producer: None,
            depends_on: all_deps,
            expected_outputs: vec![output_path.to_path_buf()],
            atomic_commits: commits,
            duration_hint_ms: duration_hint,
        });

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_demux_extras(
        &mut self,
        output_dir: &Path,
        filename_prefix: Option<&str>,
        extract_chapters: bool,
        extract_attachments: bool,
        extract_rpu: bool,
        extract_hdr10_plus: bool,
        has_explicit_chapter_op: bool,
        has_explicit_attachment_op: bool,
    ) -> Result<(), PlanError> {
        let Some(g0) = self.graphs.first() else {
            return Ok(());
        };
        let prefix = filename_prefix
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.demux_prefix());

        if !has_explicit_chapter_op && extract_chapters && !g0.chapters.is_empty() {
            if matches!(g0.container, ContainerFormat::Matroska | ContainerFormat::WebM) {
                let mkvextract_bin = self.tool(ToolKind::MkvExtract)?;
                let dest = self.claim_demux_file(output_dir.join(format!("{prefix}_chapters.xml")));
                let part = ScratchManager::part_path_preserving_ext(&dest);
                self.nodes.push(ExecutableNode {
                    id: "demux_chapters".into(),
                    label: "Extract XML chapters (mkvextract)".into(),
                    tool: ToolKind::MkvExtract,
                    resource: NodeResource::CpuIo,
                    program: mkvextract_bin,
                    args: vec![
                        "--ui-language".into(),
                        "en".into(),
                        g0.path.display().to_string(),
                        "chapters".into(),
                        part.display().to_string(),
                    ],
                    working_dir: None,
                pipe_producer: None,
                    depends_on: Vec::new(),
                    expected_outputs: vec![dest.clone()],
                    atomic_commits: vec![(part, dest)],
                    duration_hint_ms: None,
                });
            } else {
                self.warnings.push(
                    "XML chapter extraction is directly supported only for Matroska/WebM sources."
                        .into(),
                );
            }
        }

        if !has_explicit_attachment_op && extract_attachments && g0.attachments_count > 0 {
            if matches!(g0.container, ContainerFormat::Matroska | ContainerFormat::WebM) {
                let mkvextract_bin = self.tool(ToolKind::MkvExtract)?;
                let att_dir = self.claim_demux_dir(output_dir.join(format!("{prefix}_attachments")));
                let mut args = vec![
                    "--ui-language".into(),
                    "en".into(),
                    g0.path.display().to_string(),
                    "attachments".into(),
                ];
                let mut expected = Vec::new();
                for att_id in 1..=g0.attachments_count {
                    let p = att_dir.join(format!("attachment_{att_id}.bin"));
                    args.push(format!("{att_id}:{}", p.display()));
                    expected.push(p);
                }
                self.nodes.push(ExecutableNode {
                    id: "demux_attachments".into(),
                    label: format!("Extract {} attachments (mkvextract)", g0.attachments_count),
                    tool: ToolKind::MkvExtract,
                    resource: NodeResource::CpuIo,
                    program: mkvextract_bin,
                    args,
                    working_dir: None,
                pipe_producer: None,
                    depends_on: Vec::new(),
                    expected_outputs: expected,
                    atomic_commits: Vec::new(),
                    duration_hint_ms: None,
                });
            }
        }

        if extract_rpu || extract_hdr10_plus {
            let has_any_active_track_op = self
                .spec
                .track_ops
                .iter()
                .any(|op| !matches!(op.action, TrackAction::Drop));
            let g0_video_selected = g0
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Video)
                .is_some_and(|vid| {
                    self.spec.track_ops.iter().any(|op| {
                        op.source_input_index == 0
                            && op.source_track_index == vid.index
                            && !matches!(op.action, TrackAction::Drop)
                    })
                });
            // When extracting only non-video tracks (e.g. audio or subtitles only),
            // never extract Dolby Vision RPU / HDR10+ video sidecars.
            let allow_hdr_sidecars = !has_any_active_track_op || g0_video_selected;
            if allow_hdr_sidecars {
            match g0.tracks.iter().find(|t| t.kind == TrackKind::Video) {
                None => {
                    self.warnings.push(
                        "Dolby Vision RPU / HDR10+ sidecar extraction skipped: no video track present in source."
                            .into(),
                    );
                }
                Some(vid) if !is_hevc_video_track(vid) => {
                    self.warnings.push(format!(
                        "Dolby Vision RPU / HDR10+ sidecar extraction skipped: video track #{} ({}) is not HEVC.",
                        vid.index, vid.codec_name
                    ));
                }
                Some(vid) => {
                    let mediainfo_degraded = g0
                        .probe_warnings
                        .iter()
                        .any(|w| w.starts_with("MediaInfo"));
                    let (detected_dv, detected_hdr10_plus) = match &vid.details {
                        TrackDetails::Video(v) => {
                            (v.hdr.dolby_vision.is_some(), v.hdr.has_hdr10_plus)
                        }
                        _ => (false, false),
                    };

                    let should_extract_rpu = extract_rpu
                        && (detected_dv
                            || (mediainfo_degraded
                                && self.tool_paths.contains_key(&ToolKind::DoviTool)));
                    let should_extract_hdr10_plus = extract_hdr10_plus
                        && (detected_hdr10_plus
                            || (mediainfo_degraded
                                && self.tool_paths.contains_key(&ToolKind::Hdr10PlusTool)));

                    if extract_rpu && !should_extract_rpu {
                        self.warnings.push(
                            "Dolby Vision RPU (.bin) sidecar extraction skipped: no Dolby Vision metadata detected in the video stream."
                                .into(),
                        );
                    }
                    if extract_hdr10_plus && !should_extract_hdr10_plus {
                        self.warnings.push(
                            "HDR10+ (.json) sidecar extraction skipped: no dynamic HDR10+ metadata detected in the video stream."
                                .into(),
                        );
                    }

                    if should_extract_rpu || should_extract_hdr10_plus {
                        // When the video track is not already requested on disk, extract RPU/HDR10+
                        // via an in-RAM stream (`ffmpeg | dovi_tool/hdr10plus_tool`) to avoid writing
                        // 60-90 GB of raw .hevc to scratch via mkvextract.
                        let pipe_producer = self.try_hevc_pipe_producer(0, vid.index)?;
                        let (deps, raw_hevc_opt) = if pipe_producer.is_some() {
                            (Vec::new(), None)
                        } else {
                            let (raw_dep, raw_hevc) =
                                self.ensure_raw_extracted(0, vid.index, None)?;
                            (raw_dep.into_iter().collect(), Some(raw_hevc))
                        };

                        if should_extract_rpu {
                            let dovi_bin = self.tool(ToolKind::DoviTool)?;
                            let rpu_dest = self.claim_demux_file(output_dir.join(format!("{prefix}_RPU.bin")));
                            let rpu_part = ScratchManager::part_path_preserving_ext(&rpu_dest);
                            let input_arg = match &raw_hevc_opt {
                                Some(p) => p.display().to_string(),
                                None => "-".into(),
                            };
                            self.nodes.push(ExecutableNode {
                                id: "demux_extra_rpu".into(),
                                label: if pipe_producer.is_some() {
                                    "Streaming Pipe Dolby Vision RPU sidecar (.bin) (ffmpeg | dovi_tool)".into()
                                } else {
                                    "Extract Dolby Vision RPU sidecar (.bin)".into()
                                },
                                tool: ToolKind::DoviTool,
                                resource: NodeResource::CpuIo,
                                program: dovi_bin,
                                args: vec![
                                    "extract-rpu".into(),
                                    input_arg,
                                    "-o".into(),
                                    rpu_part.display().to_string(),
                                ],
                                working_dir: None,
                                pipe_producer: pipe_producer.clone(),
                                depends_on: deps.clone(),
                                expected_outputs: vec![rpu_dest.clone()],
                                atomic_commits: vec![(rpu_part, rpu_dest)],
                                duration_hint_ms: g0.duration_ms,
                            });
                        }

                        if should_extract_hdr10_plus {
                            let hdr_bin = self.tool(ToolKind::Hdr10PlusTool)?;
                            let json_dest = self.claim_demux_file(output_dir.join(format!("{prefix}_hdr10plus.json")));
                            let json_part = ScratchManager::part_path_preserving_ext(&json_dest);
                            let input_arg = match &raw_hevc_opt {
                                Some(p) => p.display().to_string(),
                                None => "-".into(),
                            };
                            self.nodes.push(ExecutableNode {
                                id: "demux_extra_hdr10plus".into(),
                                label: if pipe_producer.is_some() {
                                    "Streaming Pipe HDR10+ sidecar (.json) (ffmpeg | hdr10plus_tool)".into()
                                } else {
                                    "Extract HDR10+ sidecar (.json)".into()
                                },
                                tool: ToolKind::Hdr10PlusTool,
                                resource: NodeResource::CpuIo,
                                program: hdr_bin,
                                args: vec![
                                    "extract".into(),
                                    input_arg,
                                    "-o".into(),
                                    json_part.display().to_string(),
                                ],
                                working_dir: None,
                                pipe_producer,
                                depends_on: deps,
                                expected_outputs: vec![json_dest.clone()],
                                atomic_commits: vec![(json_part, json_dest)],
                                duration_hint_ms: g0.duration_ms,
                            });
                        }
                    }
                }
            }
            }
        }

        Ok(())
    }

    /// Merges independent extractions from the same source file into a single-pass
    /// invocation (`mkvextract` multi-track/chapters/attachments and `ffmpeg` multi-output),
    /// avoiding reading 70-400 GB files multiple times.
    fn coalesce_demux_nodes(&mut self) {
        let mut id_remap: HashMap<String, String> = HashMap::new();

        // 1. Coalesce `mkvextract` nodes per source file
        let mut mkv_groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            if node.tool == ToolKind::MkvExtract
                && node.depends_on.is_empty()
                && node.pipe_producer.is_none()
                && node.args.len() >= 5
                && node.args[0] == "--ui-language"
                && matches!(node.args[3].as_str(), "tracks" | "chapters" | "attachments")
            {
                mkv_groups.entry(node.args[2].clone()).or_default().push(idx);
            }
        }

        let mut mkv_merged_first: HashMap<usize, ExecutableNode> = HashMap::new();
        let mut remove_indices: HashSet<usize> = HashSet::new();
        let mut mkv_batch_idx = 0usize;
        let mut ff_mkv_fast_idx = 0usize;

        for (source_path, indices) in mkv_groups {
            // FFmpeg fast-path for MKV groups containing only HEVC/H.264/AC3/EAC3 tracks
            // (where `ffmpeg -c copy` bypasses mkvextract's single-threaded parser and runs ~2x faster).
            // Any `chapters` stay as a tiny `mkvextract chapters` micro-node (~50 ms via SeekHead).
            let track_node_indices: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|&i| self.nodes[i].args[3] == "tracks")
                .collect();
            let has_attachments = indices
                .iter()
                .any(|&i| self.nodes[i].args[3] == "attachments");

            let can_promote_to_ffmpeg = !track_node_indices.is_empty()
                && !has_attachments
                && self.tool_paths.contains_key(&ToolKind::Ffmpeg)
                && track_node_indices.iter().all(|&i| {
                    self.mkv_track_demux_meta
                        .get(&self.nodes[i].id)
                        .is_some_and(|m| m.ffmpeg_fast_eligible)
                });

            if can_promote_to_ffmpeg {
                let ffmpeg_bin = self.tool_paths[&ToolKind::Ffmpeg].clone();
                let first_idx = track_node_indices[0];
                let new_id = if track_node_indices.len() == 1 {
                    self.nodes[first_idx].id.clone()
                } else {
                    let id = format!("ffmpeg_mkv_demux_singlepass_{ff_mkv_fast_idx}");
                    ff_mkv_fast_idx += 1;
                    id
                };

                let mut args = vec![
                    "-nostdin".into(),
                    "-hide_banner".into(),
                    "-loglevel".into(),
                    "warning".into(),
                    "-stats".into(),
                    "-y".into(),
                    "-threads".into(),
                    "0".into(),
                    "-i".into(),
                    source_path,
                ];
                let mut expected_outputs = Vec::new();
                let mut atomic_commits = Vec::new();
                let mut duration_hint_ms = None;

                for &idx in &track_node_indices {
                    let n = &self.nodes[idx];
                    if n.id != new_id {
                        id_remap.insert(n.id.clone(), new_id.clone());
                    }
                    if let Some(meta) = self.mkv_track_demux_meta.get(&n.id) {
                        append_ffmpeg_raw_demux_output_args(&mut args, meta);
                    }
                    expected_outputs.extend(n.expected_outputs.iter().cloned());
                    atomic_commits.extend(n.atomic_commits.iter().cloned());
                    if duration_hint_ms.is_none() {
                        duration_hint_ms = n.duration_hint_ms;
                    }
                    if idx != first_idx {
                        remove_indices.insert(idx);
                    }
                }

                let label = if track_node_indices.len() == 1 {
                    let meta = &self.mkv_track_demux_meta[&self.nodes[first_idx].id];
                    format!(
                        "Fast demux track #{} ({}) via ffmpeg",
                        meta.ffprobe_stream_index, meta.codec_name
                    )
                } else {
                    format!(
                        "Single-pass fast demux ({} tracks) via ffmpeg",
                        track_node_indices.len()
                    )
                };

                mkv_merged_first.insert(
                    first_idx,
                    ExecutableNode {
                        id: new_id,
                        label,
                        tool: ToolKind::Ffmpeg,
                        resource: NodeResource::CpuIo,
                        program: ffmpeg_bin,
                        args,
                        working_dir: None,
                        pipe_producer: None,
                        depends_on: Vec::new(),
                        expected_outputs,
                        atomic_commits,
                        duration_hint_ms,
                    },
                );
                continue;
            }

            if indices.len() < 2 {
                continue;
            }

            let mut track_specs: Vec<String> = Vec::new();
            let mut seen_tids: HashSet<String> = HashSet::new();
            let mut chapters_out: Option<String> = None;
            let mut attachment_specs: Vec<String> = Vec::new();
            let mut seen_att_ids: HashSet<String> = HashSet::new();
            let mut merged_indices: Vec<usize> = Vec::new();

            for &idx in &indices {
                let node = &self.nodes[idx];
                match node.args[3].as_str() {
                    "tracks" => {
                        let specs = &node.args[4..];
                        let has_dup = specs.iter().any(|s| {
                            s.split_once(':')
                                .is_some_and(|(tid, _)| seen_tids.contains(tid))
                        });
                        if has_dup {
                            continue;
                        }
                        for s in specs {
                            if let Some((tid, _)) = s.split_once(':') {
                                seen_tids.insert(tid.to_string());
                            }
                            track_specs.push(s.clone());
                        }
                        merged_indices.push(idx);
                    }
                    "chapters" => {
                        if chapters_out.is_none() {
                            chapters_out = Some(node.args[4].clone());
                            merged_indices.push(idx);
                        }
                    }
                    "attachments" => {
                        let specs = &node.args[4..];
                        let has_dup = specs.iter().any(|s| {
                            s.split_once(':')
                                .is_some_and(|(aid, _)| seen_att_ids.contains(aid))
                        });
                        if has_dup {
                            continue;
                        }
                        for s in specs {
                            if let Some((aid, _)) = s.split_once(':') {
                                seen_att_ids.insert(aid.to_string());
                            }
                            attachment_specs.push(s.clone());
                        }
                        merged_indices.push(idx);
                    }
                    _ => {}
                }
            }

            if merged_indices.len() < 2 {
                continue;
            }

            let first_idx = merged_indices[0];
            let program = self.nodes[first_idx].program.clone();
            let new_id = format!("mkvextract_singlepass_{mkv_batch_idx}");
            mkv_batch_idx += 1;

            let mut args = vec!["--ui-language".into(), "en".into(), source_path];
            if !track_specs.is_empty() {
                args.push("tracks".into());
                args.extend(track_specs.iter().cloned());
            }
            if let Some(ch) = &chapters_out {
                args.push("chapters".into());
                args.push(ch.clone());
            }
            if !attachment_specs.is_empty() {
                args.push("attachments".into());
                args.extend(attachment_specs.iter().cloned());
            }

            let mut parts_label = Vec::new();
            if !track_specs.is_empty() {
                parts_label.push(format!("{} tracks", track_specs.len()));
            }
            if chapters_out.is_some() {
                parts_label.push("chapters".into());
            }
            if !attachment_specs.is_empty() {
                parts_label.push(format!("{} attachments", attachment_specs.len()));
            }

            let mut expected_outputs = Vec::new();
            let mut atomic_commits = Vec::new();
            let mut duration_hint_ms = None;

            for &idx in &merged_indices {
                let n = &self.nodes[idx];
                id_remap.insert(n.id.clone(), new_id.clone());
                expected_outputs.extend(n.expected_outputs.iter().cloned());
                atomic_commits.extend(n.atomic_commits.iter().cloned());
                if duration_hint_ms.is_none() {
                    duration_hint_ms = n.duration_hint_ms;
                }
                if idx != first_idx {
                    remove_indices.insert(idx);
                }
            }

            mkv_merged_first.insert(
                first_idx,
                ExecutableNode {
                    id: new_id,
                    label: format!(
                        "Single-pass extract ({}) via mkvextract",
                        parts_label.join(" + ")
                    ),
                    tool: ToolKind::MkvExtract,
                    resource: NodeResource::CpuIo,
                    program,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: Vec::new(),
                    expected_outputs,
                    atomic_commits,
                    duration_hint_ms,
                },
            );
        }

        // 2. Coalesce raw `ffmpeg` demux nodes (e.g. .m2ts, .mp4, .ts, .mov) for the same input
        let mut ff_groups: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            if node.tool == ToolKind::Ffmpeg
                && node.id.starts_with("demux_in")
                && node.depends_on.is_empty()
                && node.pipe_producer.is_none()
            {
                if let Some(i_pos) = node.args.iter().position(|a| a == "-i") {
                    if let Some(src) = node.args.get(i_pos + 1) {
                        ff_groups
                            .entry(src.clone())
                            .or_default()
                            .push((idx, i_pos + 2));
                    }
                }
            }
        }

        let mut ff_batch_idx = 0usize;
        for (source_path, entries) in ff_groups {
            if entries.len() < 2 {
                continue;
            }
            let first_idx = entries[0].0;
            let program = self.nodes[first_idx].program.clone();
            let new_id = format!("ffmpeg_demux_singlepass_{ff_batch_idx}");
            ff_batch_idx += 1;

            let mut args = vec![
                "-nostdin".into(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "warning".into(),
                "-stats".into(),
                "-y".into(),
                "-threads".into(),
                "0".into(),
                "-i".into(),
                source_path,
            ];
            let mut expected_outputs = Vec::new();
            let mut atomic_commits = Vec::new();
            let mut duration_hint_ms = None;

            for &(idx, out_start) in &entries {
                let n = &self.nodes[idx];
                id_remap.insert(n.id.clone(), new_id.clone());
                if out_start < n.args.len() {
                    args.extend(n.args[out_start..].iter().cloned());
                }
                expected_outputs.extend(n.expected_outputs.iter().cloned());
                atomic_commits.extend(n.atomic_commits.iter().cloned());
                if duration_hint_ms.is_none() {
                    duration_hint_ms = n.duration_hint_ms;
                }
                if idx != first_idx {
                    remove_indices.insert(idx);
                }
            }

            mkv_merged_first.insert(
                first_idx,
                ExecutableNode {
                    id: new_id,
                    label: format!(
                        "Single-pass demux ({} tracks) via ffmpeg",
                        entries.len()
                    ),
                    tool: ToolKind::Ffmpeg,
                    resource: NodeResource::CpuIo,
                    program,
                    args,
                    working_dir: None,
                    pipe_producer: None,
                    depends_on: Vec::new(),
                    expected_outputs,
                    atomic_commits,
                    duration_hint_ms,
                },
            );
        }

        if mkv_merged_first.is_empty() {
            return;
        }

        let mut new_nodes = Vec::with_capacity(self.nodes.len() - remove_indices.len());
        for (idx, mut node) in std::mem::take(&mut self.nodes).into_iter().enumerate() {
            if remove_indices.contains(&idx) {
                continue;
            }
            if let Some(merged) = mkv_merged_first.remove(&idx) {
                node = merged;
            } else if !node.depends_on.is_empty() {
                let mut seen_deps = HashSet::with_capacity(node.depends_on.len());
                let mut remapped = Vec::with_capacity(node.depends_on.len());
                for dep in node.depends_on {
                    let next_dep = id_remap.get(&dep).cloned().unwrap_or(dep);
                    if seen_deps.insert(next_dep.clone()) {
                        remapped.push(next_dep);
                    }
                }
                node.depends_on = remapped;
            }
            new_nodes.push(node);
        }

        self.nodes = new_nodes;
    }
}

/// Checks whether an MKV track can be extracted bit-exact and up to ~2x faster
/// with `ffmpeg -c copy` instead of mkvextract's single-threaded parser.
/// TrueHD (where `mkvextract` is ~4x faster thanks to 2 MiB write buffering),
/// DTS/DTS-HD MA, FLAC/Opus/AAC, and subtitles (PGS/VobSub/SRT/ASS) remain handled by `mkvextract`.
fn is_ffmpeg_fast_demux_track(track: &Track, ext: &str) -> bool {
    let low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    match track.kind {
        TrackKind::Video => {
            (ext == "hevc"
                && (low.contains("hevc") || low.contains("h265") || low.contains("h.265")))
                || (ext == "h264"
                    && (low.contains("avc") || low.contains("h264") || low.contains("h.264")))
        }
        TrackKind::Audio => matches!(ext, "ac3" | "eac3"),
        TrackKind::Subtitle | TrackKind::Chapters | TrackKind::Attachment => false,
    }
}

fn append_ffmpeg_raw_demux_output_args(args: &mut Vec<String>, meta: &MkvTrackDemuxMeta) {
    args.extend([
        "-map".into(),
        format!("0:{}", meta.ffprobe_stream_index),
        "-c".into(),
        "copy".into(),
    ]);
    let codec_low = format!("{} {}", meta.codec_id, meta.codec_name).to_ascii_lowercase();
    if meta.track_kind == TrackKind::Video {
        if codec_low.contains("hevc") || codec_low.contains("h265") || codec_low.contains("h.265") {
            args.extend([
                "-bsf:v".into(),
                "hevc_mp4toannexb".into(),
                "-f".into(),
                "hevc".into(),
            ]);
        } else if codec_low.contains("avc")
            || codec_low.contains("h264")
            || codec_low.contains("h.264")
        {
            args.extend([
                "-bsf:v".into(),
                "h264_mp4toannexb".into(),
                "-f".into(),
                "h264".into(),
            ]);
        }
    } else if meta.track_kind == TrackKind::Audio {
        match meta.ext {
            "ac3" => args.extend(["-f".into(), "ac3".into()]),
            "eac3" => args.extend(["-f".into(), "eac3".into()]),
            "dts" => args.extend(["-f".into(), "dts".into()]),
            _ => {}
        }
    }
    args.push(meta.part_path.display().to_string());
}

fn append_mkvmerge_track_flags(args: &mut Vec<String>, tid: u64, pt: &PreparedTrack) {
    if let Some(lang) = &pt.language {
        let norm = crate::autonamer::normalize_bcp47_tag(lang);
        args.extend(["--language".into(), format!("{tid}:{norm}")]);
    }
    if let Some(title) = &pt.title {
        args.extend(["--track-name".into(), format!("{tid}:{title}")]);
    }
    if let Some(def) = pt.is_default {
        args.extend([
            "--default-track-flag".into(),
            format!("{tid}:{}", if def { "yes" } else { "no" }),
        ]);
    }
    if let Some(forced) = pt.is_forced {
        args.extend([
            "--forced-display-flag".into(),
            format!("{tid}:{}", if forced { "yes" } else { "no" }),
        ]);
    }
    if let Some(v) = pt.flags_override.commentary {
        args.extend([
            "--commentary-flag".into(),
            format!("{tid}:{}", if v { "yes" } else { "no" }),
        ]);
    }
    if let Some(v) = pt.flags_override.hearing_impaired {
        args.extend([
            "--hearing-impaired-flag".into(),
            format!("{tid}:{}", if v { "yes" } else { "no" }),
        ]);
    }
    if let Some(v) = pt.flags_override.visual_impaired {
        args.extend([
            "--visual-impaired-flag".into(),
            format!("{tid}:{}", if v { "yes" } else { "no" }),
        ]);
    }
    if let Some(v) = pt.flags_override.text_descriptions {
        args.extend([
            "--text-descriptions-flag".into(),
            format!("{tid}:{}", if v { "yes" } else { "no" }),
        ]);
    }
    if let Some(v) = pt.flags_override.original {
        args.extend([
            "--original-flag".into(),
            format!("{tid}:{}", if v { "yes" } else { "no" }),
        ]);
    }
    if let Some(v) = pt.flags_override.enabled {
        args.extend([
            "--track-enabled-flag".into(),
            format!("{tid}:{}", if v { "yes" } else { "no" }),
        ]);
    }
    if let Some((s_num, s_den)) = pt.timestamp_scale {
        let delay = pt.delay_ms.unwrap_or(0);
        args.extend(["--sync".into(), format!("{tid}:{delay},{s_num}/{s_den}")]);
    } else if let Some(delay) = pt.delay_ms {
        if delay != 0 {
            args.extend(["--sync".into(), format!("{tid}:{delay}")]);
        }
    }
    if pt.kind == TrackKind::Video && pt.standalone_file.is_some() {
        if let Some(r) = pt.frame_rate {
            args.extend([
                "--default-duration".into(),
                format!("{tid}:{}/{}fps", r.num, r.den),
            ]);
        }
    }
}

fn is_hevc_video_track(track: &Track) -> bool {
    if track.kind != TrackKind::Video {
        return false;
    }
    let low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    low.contains("hevc") || low.contains("h265") || low.contains("h.265")
}

/// Normalizes a language code (ISO 639-1, BCP-47, ISO 639-2/B) to the ISO 639-2/T code
/// expected by SubtitleEdit / Tesseract (`--ocr-language` / `--fce-language`).
fn normalize_ocr_language_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase().replace('_', "-");
    if trimmed.is_empty() || matches!(trimmed.as_str(), "und" | "unknown" | "auto") {
        return None;
    }

    match trimmed.as_str() {
        "zh-hans" | "zh-cn" | "zh-sg" | "chi-sim" => return Some("chi_sim".into()),
        "zh-hant" | "zh-tw" | "zh-hk" | "zh-mo" | "chi-tra" => return Some("chi_tra".into()),
        "sr-latn" | "srp-latn" => return Some("srp_latn".into()),
        _ => {}
    }

    let base = trimmed.split('-').next().unwrap_or(trimmed.as_str());
    let mapped = match base {
        "af" => "afr",
        "am" => "amh",
        "ar" => "ara",
        "as" => "asm",
        "az" => "aze",
        "be" => "bel",
        "bn" => "ben",
        "bo" | "tib" => "bod",
        "bs" => "bos",
        "bg" => "bul",
        "ca" => "cat",
        "cs" | "cze" => "ces",
        "zh" | "chi" | "zho" => "chi_sim",
        "cy" | "wel" => "cym",
        "da" => "dan",
        "de" | "ger" => "deu",
        "el" | "gre" => "ell",
        "en" => "eng",
        "eo" => "epo",
        "et" => "est",
        "eu" | "baq" => "eus",
        "fa" | "per" => "fas",
        "fi" => "fin",
        "fr" | "fre" => "fra",
        "ga" => "gle",
        "gl" => "glg",
        "gu" => "guj",
        "he" | "iw" => "heb",
        "hi" => "hin",
        "hr" | "scr" => "hrv",
        "hu" => "hun",
        "hy" | "arm" => "hye",
        "id" | "in" => "ind",
        "is" | "ice" => "isl",
        "it" => "ita",
        "ja" => "jpn",
        "jv" => "jav",
        "ka" | "geo" => "kat",
        "kk" => "kaz",
        "km" => "khm",
        "kn" => "kan",
        "ko" => "kor",
        "ku" => "kur",
        "ky" => "kir",
        "la" => "lat",
        "lo" => "lao",
        "lt" => "lit",
        "lv" => "lav",
        "mk" | "mac" => "mkd",
        "ml" => "mal",
        "mn" => "mon",
        "mr" => "mar",
        "ms" | "may" => "msa",
        "mt" => "mlt",
        "my" | "bur" => "mya",
        "nb" | "nn" | "no" => "nor",
        "ne" => "nep",
        "nl" | "dut" => "nld",
        "or" => "ori",
        "pa" => "pan",
        "pl" => "pol",
        "ps" => "pus",
        "pt" => "por",
        "ro" | "rum" => "ron",
        "ru" => "rus",
        "si" => "sin",
        "sk" | "slo" => "slk",
        "sl" => "slv",
        "sq" | "alb" => "sqi",
        "sr" | "scc" => "srp",
        "sv" => "swe",
        "sw" => "swa",
        "ta" => "tam",
        "te" => "tel",
        "tg" => "tgk",
        "th" => "tha",
        "tl" => "tgl",
        "tr" => "tur",
        "ug" => "uig",
        "uk" => "ukr",
        "ur" => "urd",
        "uz" => "uzb",
        "vi" => "vie",
        "yi" => "yid",
        "mi" | "mao" => "mri",
        other => other,
    };

    Some(mapped.to_string())
}

fn elementary_extension_for_track(track: &Track) -> &'static str {
    let low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    match track.kind {
        TrackKind::Video => {
            if low.contains("hevc") || low.contains("h265") || low.contains("h.265") {
                "hevc"
            } else if low.contains("avc") || low.contains("h264") || low.contains("h.264") {
                "h264"
            } else if low.contains("av1") {
                "ivf"
            } else if low.contains("vp9") || low.contains("vp8") {
                "ivf"
            } else {
                "mkv"
            }
        }
        TrackKind::Audio => {
            if low.contains("eac3") || low.contains("e-ac-3") || low.contains("ec-3") {
                "eac3"
            } else if low.contains("ac3") || low.contains("ac-3") {
                "ac3"
            } else if low.contains("truehd") || low.contains("mlp") {
                "thd"
            } else if low.contains("dts") {
                "dts"
            } else if low.contains("flac") {
                "flac"
            } else if low.contains("opus") {
                "opus"
            } else if low.contains("aac") {
                "aac"
            } else if low.contains("pcm") || low.contains("wav") {
                "wav"
            } else {
                "mka"
            }
        }
        TrackKind::Subtitle => match &track.details {
            TrackDetails::Subtitle(s) => match s.format {
                SubtitleFormat::Srt => "srt",
                SubtitleFormat::Ass => "ass",
                SubtitleFormat::Pgs => "sup",
                SubtitleFormat::VobSub => "sub",
                SubtitleFormat::WebVtt => "vtt",
                // FFmpeg has no GPAC `.ttxt` output muxer; `.srt` is supported by MP4Box, seconv, and demux.
                SubtitleFormat::Ttxt => "srt",
                SubtitleFormat::Unknown => "srt",
            },
            _ => "srt",
        },
        TrackKind::Chapters => "xml",
        TrackKind::Attachment => "bin",
    }
}

fn audio_target_params(codec: TargetAudioCodec) -> (&'static str, &'static str, String, Option<u32>) {
    match codec {
        TargetAudioCodec::Eac3 => ("eac3", "eac3", "A_EAC3".into(), Some(1024)),
        TargetAudioCodec::Ac3 => ("ac3", "ac3", "A_AC3".into(), Some(640)),
        TargetAudioCodec::Aac => ("aac", "aac", "A_AAC".into(), Some(320)),
        TargetAudioCodec::Flac => ("flac", "flac", "A_FLAC".into(), None),
        TargetAudioCodec::Alac => ("m4a", "alac", "A_ALAC".into(), None),
        TargetAudioCodec::PcmS24le | TargetAudioCodec::WavS24le => {
            ("wav", "pcm_s24le", "A_LPCM".into(), None)
        }
        TargetAudioCodec::PcmS16le | TargetAudioCodec::WavS16le => {
            ("wav", "pcm_s16le", "A_LPCM".into(), None)
        }
        TargetAudioCodec::Opus => ("opus", "libopus", "A_OPUS".into(), Some(256)),
    }
}

fn append_audio_encoding_flags(
    args: &mut Vec<String>,
    codec: TargetAudioCodec,
    bitrate_kbps: Option<u32>,
    channels: Option<u8>,
    sample_rate_hz: Option<u32>,
) {
    if let Some(br) = bitrate_kbps {
        if !matches!(
            codec,
            TargetAudioCodec::Flac
                | TargetAudioCodec::Alac
                | TargetAudioCodec::PcmS24le
                | TargetAudioCodec::PcmS16le
                | TargetAudioCodec::WavS24le
                | TargetAudioCodec::WavS16le
        ) {
            args.extend(["-b:a".into(), format!("{br}k")]);
        }
    }
    if let Some(ch) = channels {
        args.extend(["-ac".into(), ch.to_string()]);
    }
    if let Some(sr) = sample_rate_hz {
        args.extend(["-ar".into(), sr.to_string()]);
    }
    if matches!(
        codec,
        TargetAudioCodec::PcmS24le
            | TargetAudioCodec::PcmS16le
            | TargetAudioCodec::WavS24le
            | TargetAudioCodec::WavS16le
    ) {
        args.extend(["-rf64".into(), "auto".into()]);
    } else if codec == TargetAudioCodec::Aac {
        args.extend(["-f".into(), "adts".into()]);
    }
}

fn speed_factor(preset: SpeedConversionPreset) -> f64 {
    match preset {
        SpeedConversionPreset::Pal25ToFilm23976 => (24000.0 / 1001.0) / 25.0,
        SpeedConversionPreset::Film23976ToPal25 => 25.0 / (24000.0 / 1001.0),
        SpeedConversionPreset::Pal25ToFilm24 => 24.0 / 25.0,
        SpeedConversionPreset::Film24ToFilm23976 => (24000.0 / 1001.0) / 24.0,
        SpeedConversionPreset::CustomFactor { factor } => factor,
    }
}

fn map_tsmuxer_codec(kind: TrackKind, codec_hint: &str) -> &'static str {
    let low = codec_hint.to_ascii_lowercase();
    match kind {
        TrackKind::Video => {
            if low.contains("hevc") || low.contains("265") {
                "V_MPEGH/ISO/HEVC"
            } else if low.contains("avc") || low.contains("264") {
                "V_MPEG4/ISO/AVC"
            } else {
                "V_MPEGH/ISO/HEVC"
            }
        }
        TrackKind::Audio => {
            if low.contains("truehd") || low.contains("mlp") {
                "A_MLP"
            } else if low.contains("eac3") || low.contains("e-ac-3") {
                "A_EAC3"
            } else if low.contains("ac3") {
                "A_AC3"
            } else if low.contains("dts") {
                "A_DTS"
            } else if low.contains("lpcm") || low.contains("pcm") || low.contains("wav") {
                "A_LPCM"
            } else {
                "A_AAC"
            }
        }
        TrackKind::Subtitle => {
            if low.contains("pgs") {
                "S_HDMV/PGS"
            } else {
                "S_TEXT/UTF8"
            }
        }
        TrackKind::Chapters | TrackKind::Attachment => "",
    }
}

fn append_mkvmerge_chapter_sync(
    args: &mut Vec<String>,
    delay_ms: i64,
    recal_opt: Option<InputSpeedRecalibration>,
) {
    if let Some(recal) = recal_opt {
        let d = scale_delay_ms(delay_ms, recal);
        args.extend([
            "--chapter-sync".into(),
            format!("{d},{}/{}", recal.duration_scale_num, recal.duration_scale_den),
        ]);
    } else if delay_ms != 0 {
        args.extend(["--chapter-sync".into(), delay_ms.to_string()]);
    }
}

fn append_rigaya_common_args(
    args: &mut Vec<String>,
    resolved_crop: Option<CropBox>,
    resize: Option<(u32, u32)>,
    target_fps: Option<Rational>,
    fps_mode: VideoFpsChangeMode,
    hdr_mode: VideoHdrEncodeMode,
    rpu_path_opt: Option<PathBuf>,
    hdr10plus_path_opt: Option<PathBuf>,
    out_part: &Path,
) {
    if let Some(c) = resolved_crop {
        // NVEncC / QSVEncC / VCEEncC --crop all use left,top,right,bottom order
        args.extend([
            "--crop".into(),
            format!("{},{},{},{}", c.left, c.top, c.right, c.bottom),
        ]);
    }

    if let Some((w, h)) = resize {
        args.extend(["--output-res".into(), format!("{w}x{h}")]);
    }

    match hdr_mode {
        VideoHdrEncodeMode::PreserveDynamicHdr | VideoHdrEncodeMode::Hdr10Only => {
            args.extend([
                "--colorprim".into(),
                "auto".into(),
                "--transfer".into(),
                "auto".into(),
                "--colormatrix".into(),
                "auto".into(),
                "--max-cll".into(),
                "copy".into(),
                "--master-display".into(),
                "copy".into(),
            ]);
            if hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                if let Some(rpu) = rpu_path_opt {
                    args.extend([
                        "--dolby-vision-profile".into(),
                        "8.1".into(),
                        "--dolby-vision-rpu".into(),
                        rpu.display().to_string(),
                    ]);
                }
                if let Some(json) = hdr10plus_path_opt {
                    args.extend([
                        "--dhdr10-info".into(),
                        json.display().to_string(),
                    ]);
                }
            }
        }
        VideoHdrEncodeMode::Sdr => {}
    }

    if let Some(r) = target_fps {
        let avsync = match fps_mode {
            VideoFpsChangeMode::KeepDuration => "forcecfr",
            VideoFpsChangeMode::ChangeDuration => "cfr",
        };
        args.extend([
            "--avsync".into(),
            avsync.into(),
            "--fps".into(),
            format!("{}/{}", r.num, r.den),
        ]);
    }

    args.extend([
        "--output-buf".into(),
        "64".into(),
        "-o".into(),
        out_part.display().to_string(),
    ]);
}

fn build_ffmpeg_video_filters(
    resolved_crop: Option<CropBox>,
    resize: Option<(u32, u32)>,
    target_fps: Option<Rational>,
    fps_mode: VideoFpsChangeMode,
) -> Vec<String> {
    let mut vfilters = Vec::new();
    if let Some(c) = resolved_crop {
        vfilters.push(format!(
            "crop=iw-{}-{}:ih-{}-{}:{}:{}",
            c.left, c.right, c.top, c.bottom, c.left, c.top
        ));
    }
    if let Some((w, h)) = resize {
        vfilters.push(format!("scale={w}:{h}"));
    }
    if let Some(r) = target_fps {
        match fps_mode {
            VideoFpsChangeMode::KeepDuration => {
                vfilters.push(format!("fps={}/{}", r.num, r.den));
            }
            VideoFpsChangeMode::ChangeDuration => {
                vfilters.push(format!("settb={}/{},setpts=N", r.den, r.num));
            }
        }
    }
    vfilters
}

fn append_ffmpeg_fps_output_args(
    args: &mut Vec<String>,
    codec: TargetVideoCodec,
    target_fps: Option<Rational>,
    fps_mode: VideoFpsChangeMode,
) {
    if fps_mode != VideoFpsChangeMode::ChangeDuration {
        return;
    }
    let Some(r) = target_fps else {
        return;
    };
    args.extend([
        "-enc_time_base".into(),
        format!("{}/{}", r.den, r.num),
        "-fps_mode".into(),
        "passthrough".into(),
    ]);
    match codec {
        TargetVideoCodec::Hevc => {
            args.extend([
                "-bsf:v".into(),
                format!("hevc_metadata=tick_rate={}/{}:num_ticks_poc_diff_one=1", r.num, r.den),
            ]);
        }
        TargetVideoCodec::H264 => {
            args.extend([
                "-bsf:v".into(),
                format!("h264_metadata=tick_rate={}/{}:fixed_frame_rate_flag=1", r.num, r.den),
            ]);
        }
        TargetVideoCodec::Av1 => {}
    }
}

fn normalize_qsv_preset(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("best" | "p7" | "slower" | "veryslow") => "best",
        Some("higher" | "p6" | "slow" | "quality" | "high_quality") => "higher",
        Some("high" | "p5") => "high",
        Some("balanced" | "p4" | "medium") => "balanced",
        Some("fast" | "p3") => "fast",
        Some("faster" | "p2") => "faster",
        Some("fastest" | "p1" | "veryfast" | "speed") => "fastest",
        _ => "higher",
    }
    .to_string()
}

fn normalize_vce_preset(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("slower" | "p7" | "best" | "veryslow" | "high_quality") => "slower",
        Some("slow" | "p6" | "p5" | "higher" | "high" | "quality") => "slow",
        Some("balanced" | "p4" | "medium") => "balanced",
        Some("fast" | "faster" | "fastest" | "p3" | "p2" | "p1" | "veryfast" | "speed") => "fast",
        _ => "slow",
    }
    .to_string()
}

fn normalize_ffmpeg_qsv_preset(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("veryslow" | "best" | "p7") => "veryslow",
        Some("slower" | "higher" | "p6") => "slower",
        Some("slow" | "high" | "quality" | "p5") => "slow",
        Some("medium" | "balanced" | "p4") => "medium",
        Some("fast" | "p3") => "fast",
        Some("faster" | "p2") => "faster",
        Some("veryfast" | "fastest" | "speed" | "p1") => "veryfast",
        _ => "slow",
    }
    .to_string()
}

fn normalize_ffmpeg_amf_quality(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("high_quality" | "slower" | "veryslow" | "best" | "p7") => "high_quality",
        Some("quality" | "slow" | "higher" | "high" | "p6" | "p5") => "quality",
        Some("balanced" | "medium" | "p4") => "balanced",
        Some("speed" | "fast" | "faster" | "fastest" | "veryfast" | "p3" | "p2" | "p1") => "speed",
        _ => "quality",
    }
    .to_string()
}

fn normalize_x26x_preset(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("ultrafast") => "ultrafast",
        Some("superfast") => "superfast",
        Some("veryfast" | "fastest" | "speed" | "p1") => "veryfast",
        Some("faster" | "p2") => "faster",
        Some("fast" | "p3") => "fast",
        Some("medium" | "balanced" | "p4") => "medium",
        Some("slow" | "higher" | "high" | "quality" | "p5" | "p6") => "slow",
        Some("slower") => "slower",
        Some("veryslow" | "best" | "high_quality" | "p7") => "veryslow",
        _ => "slow",
    }
    .to_string()
}

fn scale_amf_cqp(codec: TargetVideoCodec, value: f32) -> u32 {
    let clamped = VideoEncoderBackend::VceEncC.quality_range(codec).clamp(value);
    match codec {
        TargetVideoCodec::Av1 => {
            if clamped <= 51.0 {
                (clamped * 5.0).round().clamp(1.0, 255.0) as u32
            } else {
                clamped.round().clamp(1.0, 255.0) as u32
            }
        }
        TargetVideoCodec::Hevc | TargetVideoCodec::H264 => clamped as u32,
    }
}

fn build_dovi_l5_editor_json(crop: CropBox) -> String {
    serde_json::json!({
        "active_area": {
            "presets": [{
                "id": 0,
                "left": crop.left,
                "right": crop.right,
                "top": crop.top,
                "bottom": crop.bottom
            }],
            "edits": {
                "all": 0
            }
        }
    })
    .to_string()
}

fn apply_chapter_delay_ms(start_ms: u64, delay_ms: i64) -> u64 {
    if delay_ms >= 0 {
        start_ms.saturating_add(delay_ms as u64)
    } else {
        start_ms.saturating_sub(delay_ms.unsigned_abs())
    }
}

fn format_ms_ogm(ms: u64) -> String {
    let total_s = ms / 1000;
    let rem_ms = ms % 1000;
    let s = total_s % 60;
    let m = (total_s / 60) % 60;
    let h = total_s / 3600;
    format!("{h:02}:{m:02}:{s:02}.{rem_ms:03}")
}

fn format_ogm_chapters(
    chapters: &[nexusmuxer_protocol::Chapter],
    delay_ms: i64,
    scale_opt: Option<f64>,
) -> String {
    let mut lines = Vec::with_capacity(chapters.len() * 2);
    for (i, ch) in chapters.iter().enumerate() {
        let num = i + 1;
        let scaled_start = match scale_opt {
            Some(scale) => ((ch.start_ms as f64) * scale).round().max(0.0) as u64,
            None => ch.start_ms,
        };
        let ts = format_ms_ogm(apply_chapter_delay_ms(scaled_start, delay_ms));
        lines.push(format!("CHAPTER{num:02}={ts}"));
        lines.push(format!("CHAPTER{num:02}NAME={}", ch.title.replace(['\r', '\n'], " ")));
    }
    lines.join("\r\n") + "\r\n"
}

fn escape_ffmetadata(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\\' | '=' | ';' | '#' | '\n' => {
                out.push('\\');
                out.push(c);
            }
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

fn format_ffmetadata_chapters(
    chapters: &[nexusmuxer_protocol::Chapter],
    delay_ms: i64,
    total_duration_ms: Option<u64>,
    scale_opt: Option<f64>,
) -> String {
    let scale_ts = |ms: u64| match scale_opt {
        Some(scale) => ((ms as f64) * scale).round().max(0.0) as u64,
        None => ms,
    };
    let mut out = String::from(";FFMETADATA1\n");
    for (i, ch) in chapters.iter().enumerate() {
        let start = apply_chapter_delay_ms(scale_ts(ch.start_ms), delay_ms);
        let raw_end = ch
            .end_ms
            .map(|e| apply_chapter_delay_ms(scale_ts(e), delay_ms))
            .or_else(|| {
                chapters
                    .get(i + 1)
                    .map(|next| apply_chapter_delay_ms(scale_ts(next.start_ms), delay_ms))
            })
            .or_else(|| total_duration_ms.map(scale_ts))
            .unwrap_or(start);
        let end = raw_end.max(start);
        out.push_str("[CHAPTER]\nTIMEBASE=1/1000\n");
        out.push_str(&format!("START={start}\nEND={end}\n"));
        out.push_str(&format!("title={}\n", escape_ffmetadata(&ch.title)));
    }
    out
}

fn build_dovi_generate_json(max_cll: Option<u32>, max_fall: Option<u32>) -> String {
    serde_json::json!({
        "cm_version": "V29",
        "level6": {
            "max_display_mastering_luminance": 1000,
            "min_display_mastering_luminance": 1,
            "max_content_light_level": max_cll.unwrap_or(1000),
            "max_frame_average_light_level": max_fall.unwrap_or(400)
        }
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexusmuxer_protocol::{
        AudioSpeedConversion, AudioTrackDetails, CleanupPolicy, DolbyVisionInfo,
        DolbyVisionProfile, HdrInfo, SubtitleTrackDetails, VideoTrackDetails,
    };

    fn all_tools() -> HashMap<ToolKind, PathBuf> {
        ToolKind::ALL
            .iter()
            .map(|&k| (k, PathBuf::from(k.windows_filename())))
            .collect()
    }

    fn sample_graph() -> MediaGraph {
        MediaGraph {
            path: PathBuf::from("film.mkv"),
            container: ContainerFormat::Matroska,
            file_size_bytes: 20_000_000_000,
            duration_ms: Some(7_200_000),
            overall_bitrate_bps: None,
            title: Some("Film".into()),
            tracks: vec![
                Track {
                    index: 0,
                    container_track_id: Some(0),
                    ffprobe_stream_index: Some(0),
                    kind: TrackKind::Video,
                    codec_id: "V_MPEGH/ISO/HEVC".into(),
                    codec_name: "HEVC".into(),
                    language: Some("und".into()),
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Video(VideoTrackDetails {
                        width: 3840,
                        height: 2160,
                        frame_rate: Some(Rational {
                            num: 24000,
                            den: 1001,
                        }),
                        bit_depth: Some(10),
                        color_primaries: None,
                        transfer_characteristics: None,
                        matrix_coefficients: None,
                        hdr: HdrInfo::default(),
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 1,
                    container_track_id: Some(1),
                    ffprobe_stream_index: Some(1),
                    kind: TrackKind::Audio,
                    codec_id: "A_DTS".into(),
                    codec_name: "DTS-HD MA".into(),
                    language: Some("ita".into()),
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Audio(AudioTrackDetails {
                        channels: 6,
                        channel_layout: Some("5.1".into()),
                        sample_rate_hz: Some(48000),
                        is_lossless: true,
                        has_atmos: false,
                        has_dts_x: false,
                        dialnorm_db: None,
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 2,
                    container_track_id: Some(2),
                    ffprobe_stream_index: Some(2),
                    kind: TrackKind::Subtitle,
                    codec_id: "S_HDMV/PGS".into(),
                    codec_name: "PGS".into(),
                    language: Some("ita".into()),
                    title: None,
                    is_default: false,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Subtitle(SubtitleTrackDetails {
                        is_graphical: true,
                        format: SubtitleFormat::Pgs,
                    }),
                    mediainfo_text: None,
                },
            ],
            chapters: vec![],
            attachments_count: 0,
            probe_warnings: vec![],
            mediainfo_general_text: None,
        }
    }

    #[test]
    fn plans_full_dv81_sox_ocr_mkv_dag_without_cycles() {
        let g = sample_graph();
        let spec = JobSpec {
            job_id: "plan_full".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_final.mkv"),
                target_container: ContainerFormat::Matroska,
                title: Some("Film DV8.1".into()),
                keep_chapters: true,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 {
                        crop_rpu: true,
                        explicit_crop: Some(CropBox {
                            top: 140,
                            bottom: 140,
                            left: 0,
                            right: 0,
                        }),
                    }),
                    override_language: None,
                    override_title: None,
                    set_default: Some(true),
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::TranscodeAudio(AudioTranscodeSpec {
                        target_codec: TargetAudioCodec::Eac3,
                        bitrate_kbps: Some(1536),
                        channels: Some(6),
                        sample_rate_hz: Some(48000),
                        speed_conversion: Some(AudioSpeedConversion {
                            mode: SpeedConversionPreset::Pal25ToFilm23976,
                            preserve_pitch: false,
                        }),
                    }),
                    override_language: Some("ita".into()),
                    override_title: Some("ITA E-AC3".into()),
                    set_default: Some(true),
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 2,
                    action: TrackAction::OcrSubtitle(SubtitleOcrSpec {
                        target_format: TargetSubtitleFormat::Srt,
                        language: Some("ita".into()),
                        fix_common_errors: true,
                        ..Default::default()
                    }),
                    override_language: Some("ita".into()),
                    override_title: None,
                    set_default: Some(false),
                    set_forced: Some(false),
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: true,
        };

        let fake_root = std::env::temp_dir().join(format!(
            "nexmux_full_dag_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let tools_dir = fake_root.join("tools");
        let vs_dir = tools_dir.join("vs");
        let ocr_dir = tools_dir.join("ocr");
        let models_dir = ocr_dir.join("models");
        let se_dir = tools_dir.join("subtitleedit");
        std::fs::create_dir_all(&vs_dir).unwrap();
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::create_dir_all(&se_dir).unwrap();
        std::fs::write(vs_dir.join("python.exe"), b"").unwrap();
        std::fs::write(ocr_dir.join("nexmux_ocr.py"), b"").unwrap();
        std::fs::write(models_dir.join("ch_PP-OCRv5_det_mobile.onnx"), b"").unwrap();
        let se_exe = se_dir.join("seconv.exe");
        std::fs::write(&se_exe, b"").unwrap();
        let mut tools = all_tools();
        tools.insert(ToolKind::SubtitleEdit, se_exe);

        let planned = JobPlanner::plan(&spec, &[g], &tools, &PlannerOptions::default())
            .expect("Planning should succeed");
        let _ = std::fs::remove_dir_all(&fake_root);

        assert!(planned.dag.validate().is_ok());
        // Must have at least the L5 JSON file in prep_files
        assert_eq!(planned.prep_files.len(), 1);
        let audio_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "audio_speed_transcode_op1")
            .expect("Expected FFmpeg audio speed node");
        assert_eq!(audio_node.tool, ToolKind::Ffmpeg);
        assert!(audio_node.args.iter().any(|a| a.contains("asetrate=") && a.contains("resampler=soxr")));
        assert!(!planned.dag.nodes.iter().any(|n| n.id.contains("sox_")));
        // The last node must be the final MKV mux
        let last = planned.dag.nodes.last().unwrap();
        assert_eq!(last.id, "mux_mkv_final");
        assert_eq!(last.depends_on.len(), 3);
    }

    #[test]
    fn plans_audio_speed_conversion_preserve_pitch_with_rubberband() {
        let g = sample_graph();
        let spec = JobSpec {
            job_id: "plan_rubberband".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_rb.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 1,
                action: TrackAction::TranscodeAudio(AudioTranscodeSpec {
                    target_codec: TargetAudioCodec::Eac3,
                    bitrate_kbps: Some(640),
                    channels: Some(6),
                    sample_rate_hz: Some(48000),
                    speed_conversion: Some(AudioSpeedConversion {
                        mode: SpeedConversionPreset::Pal25ToFilm23976,
                        preserve_pitch: true,
                    }),
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("Rubberband planning should succeed");
        let audio_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "audio_speed_transcode_op0")
            .expect("Expected FFmpeg audio speed node");
        assert_eq!(audio_node.tool, ToolKind::Ffmpeg);
        assert!(audio_node
            .args
            .iter()
            .any(|a| a.contains("rubberband=tempo=") && a.contains("channels=together")));
    }

    #[test]
    fn plans_pure_demux_mode_with_rpu_and_hdr10plus() {
        let mut g = sample_graph();
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile8_1,
                codec_string: Some("dvhe.08.06".into()),
                enhancement_layer: None,
                has_rpu: true,
                bl_signal_compatibility_id: Some(1),
            });
            v.hdr.has_hdr10_plus = true;
        }
        let spec = JobSpec {
            job_id: "plan_demux".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_out"),
                filename_prefix: Some("test_movie".into()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: true,
                extract_hdr10_plus: true,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("Demux planning should succeed");

        assert!(planned.dag.validate().is_ok());
        assert!(planned.dag.nodes.iter().any(|n| n.id == "demux_extra_rpu"));
        assert!(planned
            .dag
            .nodes
            .iter()
            .any(|n| n.id == "demux_extra_hdr10plus"));
    }

    #[test]
    fn omits_demux_rpu_and_hdr10plus_when_absent_in_source() {
        let g = sample_graph();
        let spec = JobSpec {
            job_id: "plan_demux_sdr".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_out"),
                filename_prefix: Some("test_sdr".into()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: true,
                extract_hdr10_plus: true,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("Demux planning without DV/HDR10+ should succeed");

        assert!(planned.dag.validate().is_ok());
        assert_eq!(planned.dag.nodes.len(), 1);
        assert_eq!(planned.dag.nodes[0].tool, ToolKind::MkvExtract);
        assert_eq!(planned.dag.nodes[0].expected_outputs.len(), 2);
        assert_eq!(planned.dag.nodes[0].atomic_commits.len(), 2);
        assert!(!planned.dag.nodes.iter().any(|n| n.id == "demux_extra_rpu"));
        assert!(!planned
            .dag
            .nodes
            .iter()
            .any(|n| n.id == "demux_extra_hdr10plus"));
        assert_eq!(planned.warnings.len(), 2);
    }

    #[test]
    fn coalesces_mkvextract_tracks_and_chapters_into_single_pass() {
        let mut g = sample_graph();
        g.chapters = vec![nexusmuxer_protocol::Chapter {
            start_ms: 0,
            end_ms: Some(60_000),
            title: "Intro".into(),
            language: None,
        }];
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile8_1,
                codec_string: Some("dvhe.08.06".into()),
                enhancement_layer: None,
                has_rpu: true,
                bl_signal_compatibility_id: Some(1),
            });
        }
        let spec = JobSpec {
            job_id: "plan_demux_singlepass".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_out"),
                filename_prefix: Some("test_sp".into()),
                extract_chapters: true,
                extract_attachments: false,
                extract_rpu: true,
                extract_hdr10_plus: false,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![0, 1, 2]
                .into_iter()
                .map(|idx| TrackOperation {
                    source_input_index: 0,
                    source_track_index: idx,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                })
                .collect(),
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("Single-pass planning should succeed");

        assert!(planned.dag.validate().is_ok());
        let mkv_nodes: Vec<_> = planned
            .dag
            .nodes
            .iter()
            .filter(|n| n.tool == ToolKind::MkvExtract)
            .collect();
        assert_eq!(mkv_nodes.len(), 1);
        assert_eq!(mkv_nodes[0].id, "mkvextract_singlepass_0");
        assert!(mkv_nodes[0].args.iter().any(|a| a == "tracks"));
        assert!(mkv_nodes[0].args.iter().any(|a| a == "chapters"));
        assert_eq!(mkv_nodes[0].expected_outputs.len(), 4);
        assert_eq!(mkv_nodes[0].atomic_commits.len(), 4);

        let rpu_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "demux_extra_rpu")
            .expect("Expected RPU node");
        assert_eq!(rpu_node.depends_on, vec!["mkvextract_singlepass_0"]);
    }

    #[test]
    fn coalesces_ffmpeg_non_mkv_demux_and_uses_perf_flags() {
        let mut g = sample_graph();
        g.path = PathBuf::from("movie.m2ts");
        g.container = ContainerFormat::M2ts;

        let spec = JobSpec {
            job_id: "plan_m2ts_perf".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_m2ts"),
                filename_prefix: Some("bd".into()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![0, 1]
                .into_iter()
                .map(|idx| TrackOperation {
                    source_input_index: 0,
                    source_track_index: idx,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                })
                .collect(),
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("Single-pass m2ts planning should succeed");

        assert!(planned.dag.validate().is_ok());
        assert_eq!(planned.dag.nodes.len(), 1);
        assert_eq!(planned.dag.nodes[0].id, "ffmpeg_demux_singlepass_0");
        assert!(planned.dag.nodes[0].args.iter().any(|a| a == "-threads"));
        assert_eq!(planned.dag.nodes[0].expected_outputs.len(), 2);
    }

    #[test]
    fn plans_gpu_nvencc_node_with_gpu_resource_class() {
        let g = sample_graph();
        let spec = JobSpec {
            job_id: "plan_gpu".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("encoded.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend: VideoEncoderBackend::NvEncC,
                    codec: TargetVideoCodec::Hevc,
                    gpu_device_id: Some(0),
                    rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                    preset: Some("P7".into()),
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::Hdr10Only,
                    crop: VideoCropMode::Manual(CropBox {
                        top: 140,
                        bottom: 140,
                        left: 0,
                        right: 0,
                    }),
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: Some(true),
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::AlwaysDelete,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("GPU planning should succeed");

        assert!(planned.dag.validate().is_ok());
        let gpu_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "nvencc_encode_op0")
            .expect("Expected NVEncC node");
        assert_eq!(gpu_node.resource, NodeResource::Gpu);
        assert!(gpu_node.args.iter().any(|a| a == "0,140,0,140"));
    }

    #[test]
    fn plans_streaming_pipe_dv7_to_81_saving_raw_demux() {
        let g = sample_graph();
        let spec = JobSpec {
            job_id: "plan_pipe".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_pipe.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 {
                    crop_rpu: true,
                    explicit_crop: None,
                }),
                override_language: None,
                override_title: None,
                set_default: Some(true),
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        // With streaming pipe enabled (default): 2 nodes (pipe + mux) instead of 3 (demux + conv + mux)
        let planned_pipe = JobPlanner::plan(&spec, &[g.clone()], &all_tools(), &PlannerOptions::default())
            .expect("Streaming pipe planning should succeed");
        assert!(planned_pipe.dag.validate().is_ok());
        assert_eq!(planned_pipe.dag.nodes.len(), 2);
        assert!(planned_pipe.dag.nodes[0].pipe_producer.is_some());

        // With streaming pipe disabled: 3 disk-staged nodes
        let mut opts_disk = PlannerOptions::default();
        opts_disk.enable_streaming_pipe = false;
        let planned_disk = JobPlanner::plan(&spec, &[g], &all_tools(), &opts_disk)
            .expect("Disk-staged planning should succeed");
        assert!(planned_disk.dag.validate().is_ok());
        assert_eq!(planned_disk.dag.nodes.len(), 3);
        assert!(planned_disk.dag.nodes[0].pipe_producer.is_none());
    }

    #[test]
    fn plans_local_ocr_engines_without_nocr_and_commits_vobsub_idx() {
        assert_eq!(normalize_ocr_language_code("en").as_deref(), Some("eng"));
        assert_eq!(normalize_ocr_language_code("it-IT").as_deref(), Some("ita"));
        assert_eq!(normalize_ocr_language_code("fre").as_deref(), Some("fra"));
        assert_eq!(
            normalize_ocr_language_code("zh-TW").as_deref(),
            Some("chi_tra")
        );
        assert_eq!(normalize_ocr_language_code("und"), None);

        // Build a synthetic tools/ layout on disk so planner resolves Python/script/models/tesseract.
        let fake_root = std::env::temp_dir().join(format!(
            "nexmux_ocr_plan_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let tools_dir = fake_root.join("tools");
        let vs_dir = tools_dir.join("vs");
        let ocr_dir = tools_dir.join("ocr");
        let models_dir = ocr_dir.join("models");
        let tess_dir = tools_dir.join("tesseract");
        let tess_fast = tess_dir.join("tessdata_fast");
        let se_dir = tools_dir.join("subtitleedit");
        let se_dicts = se_dir.join("Dictionaries");
        for d in [&vs_dir, &ocr_dir, &models_dir, &tess_fast, &se_dicts] {
            std::fs::create_dir_all(d).unwrap();
        }
        let py_exe = vs_dir.join("python.exe");
        let script = ocr_dir.join("nexmux_ocr.py");
        let tess_exe = tess_dir.join("tesseract.exe");
        let se_exe = se_dir.join("seconv.exe");
        std::fs::write(&py_exe, b"").unwrap();
        std::fs::write(&script, b"").unwrap();
        std::fs::write(&tess_exe, b"").unwrap();
        std::fs::write(&se_exe, b"").unwrap();
        std::fs::write(models_dir.join("ch_PP-OCRv5_det_mobile.onnx"), b"").unwrap();

        let mut tools = all_tools();
        tools.insert(ToolKind::Tesseract, tess_exe.clone());
        tools.insert(ToolKind::SubtitleEdit, se_exe.clone());

        let mut g = sample_graph();
        g.tracks[2].codec_id = "S_VOBSUB".into();
        g.tracks[2].codec_name = "VobSub".into();
        g.tracks[2].language = Some("en".into());
        g.tracks[2].details = TrackDetails::Subtitle(SubtitleTrackDetails {
            is_graphical: true,
            format: SubtitleFormat::VobSub,
        });

        let make_spec = |engine: OcrEngineKind, target_format: TargetSubtitleFormat, fce: bool| JobSpec {
            job_id: "plan_ocr_vobsub".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_ocr.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(fake_root.clone()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 2,
                action: TrackAction::OcrSubtitle(SubtitleOcrSpec {
                    target_format,
                    language: Some("en".into()),
                    fix_common_errors: fce,
                    engine,
                    ..Default::default()
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        // PaddleOCR (default) + ASS + FCE => 2 stages (nexmux_ocr.py + seconv post-process)
        let planned = JobPlanner::plan(
            &make_spec(OcrEngineKind::PaddleOcr, TargetSubtitleFormat::Ass, true),
            std::slice::from_ref(&g),
            &tools,
            &PlannerOptions::default(),
        )
        .expect("VobSub PaddleOCR planning should succeed");

        let demux_node = &planned.dag.nodes[0];
        assert_eq!(demux_node.atomic_commits.len(), 2);
        assert!(demux_node
            .atomic_commits
            .iter()
            .any(|(part, dest)| part.extension().and_then(|e| e.to_str()) == Some("idx")
                && dest.extension().and_then(|e| e.to_str()) == Some("idx")));

        let ocr_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "subtitle_ocr_op0")
            .expect("Expected subtitle_ocr_op0 node");
        assert!(ocr_node.args.iter().any(|a| a == "paddle"));
        assert!(ocr_node.args.iter().any(|a| a.ends_with(".idx")));
        assert!(!ocr_node.args.iter().any(|a| a.contains("nocr")));

        let post_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "subtitle_post_op0")
            .expect("Expected subtitle_post_op0 node");
        assert_eq!(post_node.args[1], "AdvancedSubStationAlpha");
        assert!(post_node.args.iter().any(|a| a == "--fix-common-errors"));
        assert!(post_node.args.iter().any(|a| a == "--fce-language:eng"));
        assert!(post_node
            .args
            .iter()
            .any(|a| a.starts_with("--dictionary-folder:")));

        // Tesseract 5 + SRT without FCE => 1 stage directly
        let planned_tess = JobPlanner::plan(
            &make_spec(OcrEngineKind::Tesseract, TargetSubtitleFormat::Srt, false),
            &[g],
            &tools,
            &PlannerOptions::default(),
        )
        .expect("Tesseract planning should succeed");
        let tess_node = planned_tess
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "subtitle_ocr_op0")
            .unwrap();
        assert!(tess_node.args.iter().any(|a| a == "tesseract"));
        assert!(tess_node.args.iter().any(|a| a.contains("tessdata_fast")));
        assert!(planned_tess
            .dag
            .nodes
            .iter()
            .all(|n| n.id != "subtitle_post_op0"));

        let _ = std::fs::remove_dir_all(&fake_root);
    }

    #[test]
    fn promotes_mkv_hevc_only_demux_to_fast_ffmpeg_and_keeps_chapters_micro_node() {
        let mut g = sample_graph();
        g.chapters = vec![nexusmuxer_protocol::Chapter {
            start_ms: 0,
            end_ms: Some(60_000),
            title: "Intro".into(),
            language: None,
        }];
        let spec = JobSpec {
            job_id: "plan_hevc_fast_demux".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_out"),
                filename_prefix: Some("fast".into()),
                extract_chapters: true,
                extract_attachments: false,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("Fast HEVC demux planning should succeed");

        assert!(planned.dag.validate().is_ok());
        let video_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id.starts_with("demux_in0_t0_"))
            .expect("Expected video demux node");
        assert_eq!(video_node.tool, ToolKind::Ffmpeg);
        assert!(video_node.args.iter().any(|a| a == "hevc_mp4toannexb"));

        let ch_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "demux_chapters")
            .expect("Expected mkvextract chapters micro-node");
        assert_eq!(ch_node.tool, ToolKind::MkvExtract);
        assert!(ch_node.args.iter().any(|a| a == "chapters"));
    }

    #[test]
    fn demux_extras_rpu_without_video_copy_uses_streaming_pipe_not_mkvextract() {
        let mut g = sample_graph();
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile8_1,
                codec_string: Some("dvhe.08.06".into()),
                enhancement_layer: None,
                has_rpu: true,
                bl_signal_compatibility_id: Some(1),
            });
            v.hdr.has_hdr10_plus = true;
        }
        let spec = JobSpec {
            job_id: "plan_demux_rpu_pipe".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_out"),
                filename_prefix: Some("audio_only".into()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: true,
                extract_hdr10_plus: true,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: Vec::new(), // Explicit request for RPU/HDR10+ sidecars only without extracting video to disk
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("RPU pipe demux planning should succeed");

        assert!(planned.dag.validate().is_ok());
        // No raw HEVC video extraction to disk
        assert!(!planned
            .dag
            .nodes
            .iter()
            .any(|n| n.expected_outputs.iter().any(|p| p.extension().and_then(|e| e.to_str()) == Some("hevc"))));

        let rpu_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "demux_extra_rpu")
            .expect("Expected demux_extra_rpu node");
        assert!(rpu_node.pipe_producer.is_some());
        assert!(rpu_node.depends_on.is_empty());

        let hdr_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "demux_extra_hdr10plus")
            .expect("Expected demux_extra_hdr10plus node");
        assert!(hdr_node.pipe_producer.is_some());
        assert!(hdr_node.depends_on.is_empty());
    }

    #[test]
    fn demux_audio_only_never_extracts_rpu_or_hdr10plus() {
        let mut g = sample_graph();
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile8_1,
                codec_string: Some("dvhe.08.06".into()),
                enhancement_layer: None,
                has_rpu: true,
                bl_signal_compatibility_id: Some(1),
            });
            v.hdr.has_hdr10_plus = true;
        }
        let spec = JobSpec {
            job_id: "plan_demux_audio_only_no_hdr".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_out"),
                filename_prefix: Some("audio_only".into()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: true,
                extract_hdr10_plus: true,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0, // Video excluded (Drop)
                    action: TrackAction::Drop,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1, // Audio only selected
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("Audio-only demux planning should succeed");

        assert!(planned.dag.validate().is_ok());
        assert_eq!(planned.dag.nodes.len(), 1);
        assert!(!planned.dag.nodes.iter().any(|n| n.id == "demux_extra_rpu"));
        assert!(!planned.dag.nodes.iter().any(|n| n.id == "demux_extra_hdr10plus"));
        assert!(!planned
            .dag
            .nodes
            .iter()
            .any(|n| matches!(n.tool, ToolKind::DoviTool | ToolKind::Hdr10PlusTool)));
    }

    #[test]
    fn nvencc_preserve_dynamic_hdr_extracts_rpu_via_streaming_pipe() {
        let mut g = sample_graph();
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile7,
                codec_string: Some("dvhe.07.06".into()),
                enhancement_layer: None,
                has_rpu: true,
                bl_signal_compatibility_id: Some(6),
            });
            v.hdr.has_hdr10_plus = true;
        }
        let spec = JobSpec {
            job_id: "plan_nvencc_pipe".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("encoded_dv.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend: VideoEncoderBackend::NvEncC,
                    codec: TargetVideoCodec::Hevc,
                    gpu_device_id: Some(0),
                    rate_control: VideoRateControl::ConstantQuality { value: 18.0 },
                    preset: Some("P6".into()),
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::PreserveDynamicHdr,
                    crop: VideoCropMode::None,
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("NVEncC PreserveDynamicHdr planning should succeed");

        assert!(planned.dag.validate().is_ok());
        assert!(!planned
            .dag
            .nodes
            .iter()
            .any(|n| n.tool == ToolKind::MkvExtract));

        let rpu_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "nvencc_extract_rpu_op0")
            .expect("Expected RPU node for NVEncC");
        assert!(rpu_node.pipe_producer.is_some());
        assert!(rpu_node.depends_on.is_empty());

        let hdr_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "nvencc_extract_hdr10plus_op0")
            .expect("Expected HDR10+ node for NVEncC");
        assert!(hdr_node.pipe_producer.is_some());
        assert!(hdr_node.depends_on.is_empty());
    }

    #[test]
    fn plans_intel_qsvencc_with_icq_1based_device_and_dynamic_hdr_pipe() {
        let mut g = sample_graph();
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile8_1,
                codec_string: Some("dvhe.08.06".into()),
                enhancement_layer: None,
                has_rpu: true,
                bl_signal_compatibility_id: Some(1),
            });
            v.hdr.has_hdr10_plus = true;
        }
        let spec = JobSpec {
            job_id: "plan_qsvencc".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_qsv.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend: VideoEncoderBackend::QsvEncC,
                    codec: TargetVideoCodec::Hevc,
                    gpu_device_id: Some(0), // Must be omitted so QSVEncC auto-selects (1-based)
                    rate_control: VideoRateControl::ConstantQuality { value: 20.4 },
                    preset: Some("P6".into()),
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::PreserveDynamicHdr,
                    crop: VideoCropMode::None,
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default())
            .expect("QSVEncC planning should succeed");
        let node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "qsvencc_encode_op0")
            .expect("Expected QSVEncC node");
        assert_eq!(node.resource, NodeResource::Gpu);
        assert_eq!(node.tool, ToolKind::QsvEncC);
        assert!(!node.args.iter().any(|a| a == "-d"));
        assert!(node.args.windows(2).any(|w| w == ["--icq", "20"]));
        assert!(node.args.windows(2).any(|w| w == ["--quality", "higher"]));
        assert!(node.args.iter().any(|a| a == "--dolby-vision-rpu"));
        assert!(node.args.iter().any(|a| a == "--dhdr10-info"));
        assert!(planned
            .dag
            .nodes
            .iter()
            .any(|n| n.id == "qsvencc_extract_rpu_op0" && n.pipe_producer.is_some()));
        assert!(planned
            .dag
            .nodes
            .iter()
            .any(|n| n.id == "qsvencc_extract_hdr10plus_op0" && n.pipe_producer.is_some()));
    }

    #[test]
    fn plans_amd_vceencc_and_ffmpeg_qsv_amf() {
        let g = sample_graph();
        let make_spec = |backend: VideoEncoderBackend, codec: TargetVideoCodec, crop: VideoCropMode| JobSpec {
            job_id: "plan_vendor".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_vendor.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend,
                    codec,
                    gpu_device_id: Some(0),
                    rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                    preset: Some("P6".into()),
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::Hdr10Only,
                    crop,
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let vce_plan = JobPlanner::plan(
            &make_spec(VideoEncoderBackend::VceEncC, TargetVideoCodec::Av1, VideoCropMode::None),
            std::slice::from_ref(&g),
            &all_tools(),
            &PlannerOptions::default(),
        )
        .expect("VCEEncC AV1 plan");
        let vce_node = vce_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "vceencc_encode_op0")
            .unwrap();
        assert_eq!(vce_node.tool, ToolKind::VceEncC);
        assert!(vce_node.args.windows(2).any(|w| w == ["--cqp", "100"]));
        assert!(vce_node.args.windows(2).any(|w| w == ["--preset", "slow"]));

        let ff_qsv_plan = JobPlanner::plan(
            &make_spec(
                VideoEncoderBackend::FfmpegQsv,
                TargetVideoCodec::Hevc,
                VideoCropMode::Manual(CropBox {
                    top: 140,
                    bottom: 140,
                    left: 0,
                    right: 0,
                }),
            ),
            std::slice::from_ref(&g),
            &all_tools(),
            &PlannerOptions::default(),
        )
        .expect("FFmpeg QSV plan");
        let qsv_node = ff_qsv_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "ffmpeg_qsv_op0")
            .unwrap();
        assert!(qsv_node.args.windows(2).any(|w| w == ["-hwaccel", "d3d11va"]));
        assert!(!qsv_node.args.iter().any(|a| a == "-hwaccel_output_format"));
        assert!(qsv_node.args.windows(2).any(|w| w == ["-global_quality", "20"]));

        let ff_amf_plan = JobPlanner::plan(
            &make_spec(
                VideoEncoderBackend::FfmpegAmf,
                TargetVideoCodec::Hevc,
                VideoCropMode::None,
            ),
            &[g],
            &all_tools(),
            &PlannerOptions::default(),
        )
        .expect("FFmpeg AMF plan");
        let amf_node = ff_amf_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "ffmpeg_amf_op0")
            .unwrap();
        assert!(amf_node.args.windows(2).any(|w| w == ["-c:v", "hevc_amf"]));
        assert!(amf_node.args.windows(2).any(|w| w == ["-rc", "cqp"]));
        assert!(!amf_node.args.iter().any(|a| a == "-qp_b"));
    }

    #[test]
    fn mp4_copy_from_8k_ts_uses_direct_ffmpeg_remux() {
        let g = MediaGraph {
            path: PathBuf::from(r"D:\Video\sample_8k.ts"),
            container: ContainerFormat::MpegTs,
            file_size_bytes: 5_000_000_000,
            duration_ms: Some(120_000),
            overall_bitrate_bps: None,
            title: None,
            tracks: vec![
                Track {
                    index: 0,
                    container_track_id: Some(256),
                    ffprobe_stream_index: Some(0),
                    kind: TrackKind::Video,
                    codec_id: "hev1".into(),
                    codec_name: "HEVC".into(),
                    language: None,
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Video(VideoTrackDetails {
                        width: 7680,
                        height: 4320,
                        frame_rate: Some(Rational { num: 60, den: 1 }),
                        bit_depth: Some(10),
                        color_primaries: Some("bt2020".into()),
                        transfer_characteristics: Some("smpte2084".into()),
                        matrix_coefficients: Some("bt2020nc".into()),
                        hdr: HdrInfo::default(),
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 1,
                    container_track_id: Some(257),
                    ffprobe_stream_index: Some(1),
                    kind: TrackKind::Audio,
                    codec_id: "aac".into(),
                    codec_name: "AAC".into(),
                    language: Some("eng".into()),
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Audio(AudioTrackDetails {
                        channels: 2,
                        channel_layout: Some("stereo".into()),
                        sample_rate_hz: Some(48_000),
                        is_lossless: false,
                        has_atmos: false,
                        has_dts_x: false,
                        dialnorm_db: None,
                    }),
                    mediainfo_text: None,
                },
            ],
            chapters: Vec::new(),
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        };
        let spec = JobSpec {
            job_id: "j_8k_ts_mp4".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\sample_8k.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: true,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        assert_eq!(planned.dag.nodes.len(), 1);
        let node = &planned.dag.nodes[0];
        assert_eq!(node.id, "mux_mp4_final");
        assert_eq!(node.tool, ToolKind::Ffmpeg);
        assert!(node.args.windows(2).any(|w| w == ["-fflags", "+genpts"]));
        assert!(node.args.windows(2).any(|w| w == ["-c:v:0", "copy"]));
        assert!(node.args.windows(2).any(|w| w == ["-tag:v:0", "hvc1"]));
        assert!(node
            .args
            .windows(2)
            .any(|w| w == ["-bsf:a:0", "aac_adtstoasc"]));
        assert!(node
            .args
            .windows(2)
            .any(|w| w == ["-avoid_negative_ts", "make_zero"]));
        assert!(
            !node.args.windows(2).any(|w| w == ["-movflags", "+faststart"]),
            "FFmpeg MP4 mux must not pass +faststart by default"
        );
    }

    #[test]
    fn mp4_faststart_flag_adds_movflags_when_enabled() {
        let g = MediaGraph {
            path: PathBuf::from(r"D:\Video\sample.mkv"),
            container: ContainerFormat::Matroska,
            file_size_bytes: 1_000_000_000,
            duration_ms: Some(60_000),
            overall_bitrate_bps: None,
            title: None,
            tracks: vec![Track {
                index: 0,
                container_track_id: Some(0),
                ffprobe_stream_index: Some(0),
                kind: TrackKind::Video,
                codec_id: "V_MPEGH/ISO/HEVC".into(),
                codec_name: "HEVC".into(),
                language: None,
                title: None,
                is_default: true,
                is_forced: false,
                flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                delay_ms: 0,
                bitrate_bps: None,
                details: TrackDetails::Video(VideoTrackDetails {
                    width: 3840,
                    height: 2160,
                    frame_rate: Some(Rational { num: 24000, den: 1001 }),
                    bit_depth: Some(10),
                    color_primaries: None,
                    transfer_characteristics: None,
                    matrix_coefficients: None,
                    hdr: HdrInfo::default(),
                }),
                mediainfo_text: None,
            }],
            chapters: Vec::new(),
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        };
        let spec = JobSpec {
            job_id: "j_faststart_on".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\sample.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: true,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        let node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mp4_final")
            .unwrap();
        assert_eq!(node.tool, ToolKind::Ffmpeg);
        assert!(node.args.windows(2).any(|w| w == ["-movflags", "+faststart"]));
    }

    fn make_dv_test_graph(
        path: &str,
        container: ContainerFormat,
        profile: DolbyVisionProfile,
        codec_string: &str,
    ) -> MediaGraph {
        MediaGraph {
            path: PathBuf::from(path),
            container,
            file_size_bytes: 5_000_000_000,
            duration_ms: Some(120_000),
            overall_bitrate_bps: None,
            title: None,
            tracks: vec![Track {
                index: 0,
                container_track_id: Some(0),
                ffprobe_stream_index: Some(0),
                kind: TrackKind::Video,
                codec_id: "V_MPEGH/ISO/HEVC".into(),
                codec_name: "HEVC".into(),
                language: None,
                title: None,
                is_default: true,
                is_forced: false,
                flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                delay_ms: 0,
                bitrate_bps: None,
                details: TrackDetails::Video(VideoTrackDetails {
                    width: 3840,
                    height: 2160,
                    frame_rate: Some(Rational { num: 24000, den: 1001 }),
                    bit_depth: Some(10),
                    color_primaries: Some("bt2020".into()),
                    transfer_characteristics: Some("smpte2084".into()),
                    matrix_coefficients: Some("bt2020nc".into()),
                    hdr: HdrInfo {
                        dolby_vision: Some(DolbyVisionInfo {
                            profile,
                            codec_string: Some(codec_string.into()),
                            enhancement_layer: None,
                            has_rpu: true,
                            bl_signal_compatibility_id: Some(
                                if profile == DolbyVisionProfile::Profile5 { 0 } else { 1 }
                            ),
                        }),
                        ..HdrInfo::default()
                    },
                }),
                mediainfo_text: None,
            }],
            chapters: Vec::new(),
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        }
    }

    #[test]
    fn mp4_dv81_fast_remux_uses_single_pass_ffmpeg_with_hvc1_and_no_demux() {
        let g = make_dv_test_graph(
            r"D:\Video\dv81_movie.mkv",
            ContainerFormat::Matroska,
            DolbyVisionProfile::Profile8_1,
            "dvhe.08.06",
        );
        let spec = JobSpec {
            job_id: "j_dv81_fast".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv81_movie.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::FfmpegFastRemux,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        assert_eq!(planned.dag.nodes.len(), 1);
        let node = &planned.dag.nodes[0];
        assert_eq!(node.id, "mux_mp4_final");
        assert_eq!(node.tool, ToolKind::Ffmpeg);
        assert!(node.label.contains("Fast Remux"));
        assert!(node.args.windows(2).any(|w| w == ["-tag:v:0", "hvc1"]));
        assert!(node.args.windows(2).any(|w| w == ["-strict", "-2"]));
        assert!(!node.args.windows(2).any(|w| w == ["-movflags", "+faststart"]));
        assert!(planned.warnings.is_empty());
    }

    #[test]
    fn mp4_dv5_fast_remux_uses_dvh1_tag() {
        let g = make_dv_test_graph(
            r"D:\Video\dv5_movie.mkv",
            ContainerFormat::Matroska,
            DolbyVisionProfile::Profile5,
            "dvhe.05.06",
        );
        let spec = JobSpec {
            job_id: "j_dv5_fast".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv5_movie.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::FfmpegFastRemux,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        assert_eq!(planned.dag.nodes.len(), 1);
        let node = &planned.dag.nodes[0];
        assert_eq!(node.tool, ToolKind::Ffmpeg);
        assert!(node.args.windows(2).any(|w| w == ["-tag:v:0", "dvh1"]));
        assert!(node.args.windows(2).any(|w| w == ["-strict", "-2"]));
    }

    #[test]
    fn mp4_dv_fast_remux_falls_back_to_mp4box_for_profile7_mov_and_processed_video() {
        let base_op = |action: TrackAction| TrackOperation {
            source_input_index: 0,
            source_track_index: 0,
            action,
            override_language: None,
            override_title: None,
            set_default: None,
            set_forced: None,
            set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
            delay_ms_override: None,
            frame_rate_override: None,
            demux_filename_override: None,
        };

        // (a) DV Profile 7 Copy -> MP4Box fallback
        let g_p7 = make_dv_test_graph(
            r"D:\Video\dv7.mkv",
            ContainerFormat::Matroska,
            DolbyVisionProfile::Profile7,
            "dvhe.07.06",
        );
        let spec_p7 = JobSpec {
            job_id: "j_fb_p7".into(),
            inputs: vec![g_p7.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv7.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::FfmpegFastRemux,
            },
            scratch_dir: None,
            track_ops: vec![base_op(TrackAction::Copy)],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_p7 =
            JobPlanner::plan(&spec_p7, &[g_p7], &all_tools(), &PlannerOptions::default()).unwrap();
        let node_p7 = planned_p7
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mp4_final")
            .unwrap();
        assert_eq!(node_p7.tool, ToolKind::Mp4Box);
        assert!(!planned_p7.warnings.is_empty());

        // (b) .mov container with DV 8.1 Copy -> MP4Box fallback
        let g_mov = make_dv_test_graph(
            r"D:\Video\dv81.mkv",
            ContainerFormat::Matroska,
            DolbyVisionProfile::Profile8_1,
            "dvhe.08.06",
        );
        let spec_mov = JobSpec {
            job_id: "j_fb_mov".into(),
            inputs: vec![g_mov.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv81.mov"),
                target_container: ContainerFormat::Mov,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::FfmpegFastRemux,
            },
            scratch_dir: None,
            track_ops: vec![base_op(TrackAction::Copy)],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_mov =
            JobPlanner::plan(&spec_mov, &[g_mov], &all_tools(), &PlannerOptions::default()).unwrap();
        let node_mov = planned_mov
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mp4_final")
            .unwrap();
        assert_eq!(node_mov.tool, ToolKind::Mp4Box);
        assert!(!planned_mov.warnings.is_empty());

        // (c) DV 7 -> 8.1 ProcessHdr to .mp4 -> MP4Box fallback
        let g_proc = make_dv_test_graph(
            r"D:\Video\dv7_proc.mkv",
            ContainerFormat::Matroska,
            DolbyVisionProfile::Profile7,
            "dvhe.07.06",
        );
        let spec_proc = JobSpec {
            job_id: "j_fb_proc".into(),
            inputs: vec![g_proc.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv7_proc.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::FfmpegFastRemux,
            },
            scratch_dir: None,
            track_ops: vec![base_op(TrackAction::ProcessHdr(
                HdrProcessingOp::ConvertDv7To81 {
                    crop_rpu: false,
                    explicit_crop: None,
                },
            ))],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_proc =
            JobPlanner::plan(&spec_proc, &[g_proc], &all_tools(), &PlannerOptions::default())
                .unwrap();
        let node_proc = planned_proc
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mp4_final")
            .unwrap();
        assert_eq!(node_proc.tool, ToolKind::Mp4Box);
        assert!(!planned_proc.warnings.is_empty());
    }

    #[test]
    fn mp4_dolby_vision_copy_keeps_mp4box_with_forcesync() {
        let g = MediaGraph {
            path: PathBuf::from(r"D:\Video\dv_movie.mkv"),
            container: ContainerFormat::Matroska,
            file_size_bytes: 5_000_000_000,
            duration_ms: Some(120_000),
            overall_bitrate_bps: None,
            title: None,
            tracks: vec![Track {
                index: 0,
                container_track_id: Some(0),
                ffprobe_stream_index: Some(0),
                kind: TrackKind::Video,
                codec_id: "V_MPEGH/ISO/HEVC".into(),
                codec_name: "HEVC".into(),
                language: None,
                title: None,
                is_default: true,
                is_forced: false,
                flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                delay_ms: 0,
                bitrate_bps: None,
                details: TrackDetails::Video(VideoTrackDetails {
                    width: 3840,
                    height: 2160,
                    frame_rate: Some(Rational {
                        num: 24000,
                        den: 1001,
                    }),
                    bit_depth: Some(10),
                    color_primaries: Some("bt2020".into()),
                    transfer_characteristics: Some("smpte2084".into()),
                    matrix_coefficients: Some("bt2020nc".into()),
                    hdr: HdrInfo {
                        dolby_vision: Some(DolbyVisionInfo {
                            profile: DolbyVisionProfile::Profile8_1,
                            codec_string: Some("dvhe.08.06".into()),
                            enhancement_layer: None,
                            has_rpu: true,
                            bl_signal_compatibility_id: Some(1),
                        }),
                        ..HdrInfo::default()
                    },
                }),
                mediainfo_text: None,
            }],
            chapters: Vec::new(),
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        };
        let spec = JobSpec {
            job_id: "j_dv_mp4".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv_movie.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        let mp4_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mp4_final")
            .unwrap();
        assert_eq!(mp4_node.tool, ToolKind::Mp4Box);
        assert!(mp4_node.args.iter().any(|a| a.contains(":forcesync")));
    }

    #[test]
    fn explicit_chapters_track_avoids_duplicate_demux_and_honors_drop() {
        use nexusmuxer_protocol::{Chapter, ChapterTrackDetails};
        let g = MediaGraph {
            path: PathBuf::from(r"D:\Video\ch_test.mkv"),
            container: ContainerFormat::Matroska,
            file_size_bytes: 1_000_000,
            duration_ms: Some(120_000),
            overall_bitrate_bps: None,
            title: None,
            tracks: vec![
                Track {
                    index: 0,
                    container_track_id: Some(0),
                    ffprobe_stream_index: Some(0),
                    kind: TrackKind::Video,
                    codec_id: "V_MPEGH/ISO/HEVC".into(),
                    codec_name: "HEVC".into(),
                    language: None,
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Video(VideoTrackDetails {
                        width: 1920,
                        height: 1080,
                        frame_rate: Some(Rational { num: 24, den: 1 }),
                        bit_depth: Some(8),
                        color_primaries: None,
                        transfer_characteristics: None,
                        matrix_coefficients: None,
                        hdr: HdrInfo::default(),
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 1,
                    container_track_id: None,
                    ffprobe_stream_index: None,
                    kind: TrackKind::Chapters,
                    codec_id: "C_MATROSKA".into(),
                    codec_name: "Chapters".into(),
                    language: Some("eng".into()),
                    title: None,
                    is_default: false,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Chapters(ChapterTrackDetails {
                        count: 2,
                        format: "Matroska XML".into(),
                    }),
                    mediainfo_text: None,
                },
            ],
            chapters: vec![
                Chapter {
                    start_ms: 0,
                    end_ms: Some(60_000),
                    title: "Intro".into(),
                    language: Some("eng".into()),
                },
                Chapter {
                    start_ms: 60_000,
                    end_ms: Some(120_000),
                    title: "End".into(),
                    language: Some("eng".into()),
                },
            ],
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        };

        // Demux with explicit Chapters Copy => only one chapter extraction
        let demux_spec = JobSpec {
            job_id: "j_ch_demux".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from(r"D:\Out"),
                filename_prefix: None,
                extract_chapters: true,
                extract_attachments: false,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars: Vec::new(),
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 1,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_demux = JobPlanner::plan(
            &demux_spec,
            std::slice::from_ref(&g),
            &all_tools(),
            &PlannerOptions::default(),
        )
        .unwrap();
        let ch_nodes = planned_demux
            .dag
            .nodes
            .iter()
            .filter(|n| n.args.iter().any(|a| a == "chapters"))
            .count();
        assert_eq!(ch_nodes, 1);

        // MKV mux with explicit Chapters Drop => --no-chapters emitted even if keep_chapters=true
        let mkv_drop_spec = JobSpec {
            job_id: "j_ch_drop".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Out\out.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: true,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::Drop,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_mkv =
            JobPlanner::plan(&mkv_drop_spec, &[g], &all_tools(), &PlannerOptions::default())
                .unwrap();
        let mkv_node = planned_mkv
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mkv_final")
            .unwrap();
        assert!(mkv_node.args.iter().any(|a| a == "--no-chapters"));
    }

    #[test]
    fn hybrid_gpu_routing_selects_avsw_for_nvencc_av1_and_qsv_decode_for_ffmpeg_nvenc() {
        use nexusmuxer_protocol::{GpuDeviceInfo, GpuVendor, HardwareCapabilities};

        let hw = HardwareCapabilities {
            cuda_available: true,
            nvdec_available: true,
            nvenc_available: true,
            nvencc_available: true,
            ffmpeg_nvenc_available: true,
            ffmpeg_cuda_hwaccel: true,
            qsv_available: true,
            qsvencc_available: true,
            ffmpeg_qsv_hwaccel: true,
            ffmpeg_d3d11va_hwaccel: true,
            gpus: vec![
                GpuDeviceInfo {
                    device_id: 0,
                    vendor: GpuVendor::Nvidia,
                    name: "NVIDIA GeForce RTX 2060".into(),
                    vram_mb: Some(6144),
                    driver_version: Some("591.44".into()),
                    supports_h264: true,
                    supports_hevc: true,
                    supports_hevc_10bit: true,
                    supports_av1: false,
                    supports_dynamic_hdr_encode: true,
                    supports_h264_decode: true,
                    supports_hevc_decode: true,
                    supports_hevc_10bit_decode: true,
                    supports_av1_decode: false,
                    supports_vp9_decode: true,
                    is_integrated: false,
                },
                GpuDeviceInfo {
                    device_id: 1,
                    vendor: GpuVendor::Intel,
                    name: "Intel Iris Xe Graphics".into(),
                    vram_mb: Some(1024),
                    driver_version: Some("31.0.101.3222".into()),
                    supports_h264: true,
                    supports_hevc: true,
                    supports_hevc_10bit: true,
                    supports_av1: false,
                    supports_dynamic_hdr_encode: true,
                    supports_h264_decode: true,
                    supports_hevc_decode: true,
                    supports_hevc_10bit_decode: true,
                    supports_av1_decode: true,
                    supports_vp9_decode: true,
                    is_integrated: true,
                },
            ],
            ..Default::default()
        };

        let mut av1_graph = sample_graph();
        av1_graph.tracks[0].codec_id = "V_AV1".into();
        av1_graph.tracks[0].codec_name = "AV1".into();
        if let TrackDetails::Video(ref mut v) = av1_graph.tracks[0].details {
            v.bit_depth = Some(10);
            v.hdr = HdrInfo::default();
        }

        let opts = PlannerOptions {
            hardware: Some(hw.clone()),
            ..Default::default()
        };

        // 1. AV1 input + NVEncC on RTX 2060 must switch from --avhw to --avsw
        let nvencc_av1_spec = JobSpec {
            job_id: "route_nvencc_av1".into(),
            inputs: vec![av1_graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Out\av1_to_hevc.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend: VideoEncoderBackend::NvEncC,
                    codec: TargetVideoCodec::Hevc,
                    gpu_device_id: Some(0),
                    rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                    preset: Some("P6".into()),
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::Sdr,
                    crop: VideoCropMode::None,
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_av1 = JobPlanner::plan(&nvencc_av1_spec, &[av1_graph.clone()], &all_tools(), &opts).unwrap();
        let node = planned_av1.dag.nodes.iter().find(|n| n.id == "nvencc_encode_op0").unwrap();
        assert!(node.args.iter().any(|a| a == "--avsw"));
        assert!(!node.args.iter().any(|a| a == "--avhw"));

        // 2. HEVC 10-bit DV input + NVEncC on RTX 2060 keeps --avhw
        let hevc_graph = sample_graph();
        let nvencc_hevc_spec = JobSpec {
            job_id: "route_nvencc_hevc".into(),
            inputs: vec![hevc_graph.path.clone()],
            ..nvencc_av1_spec.clone()
        };
        let planned_hevc = JobPlanner::plan(&nvencc_hevc_spec, &[hevc_graph], &all_tools(), &opts).unwrap();
        let node_hevc = planned_hevc.dag.nodes.iter().find(|n| n.id == "nvencc_encode_op0").unwrap();
        assert!(node_hevc.args.iter().any(|a| a == "--avhw"));

        // 3. AV1 10-bit input + FFmpeg NVENC on hybrid RTX 2060 + Iris Xe offloads decode to QSV p010le
        let ff_av1_spec = JobSpec {
            job_id: "route_ff_nvenc_av1".into(),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend: VideoEncoderBackend::FfmpegNvenc,
                    codec: TargetVideoCodec::Hevc,
                    gpu_device_id: Some(0),
                    rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                    preset: Some("p6".into()),
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::Sdr,
                    crop: VideoCropMode::None,
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            ..nvencc_av1_spec
        };
        let planned_ff = JobPlanner::plan(&ff_av1_spec, &[av1_graph], &all_tools(), &opts).unwrap();
        let node_ff = planned_ff.dag.nodes.iter().find(|n| n.id == "ffmpeg_nvenc_op0").unwrap();
        assert!(node_ff.args.windows(2).any(|w| w == ["-hwaccel", "qsv"]));
        assert!(node_ff.args.windows(2).any(|w| w == ["-hwaccel_output_format", "p010le"]));
        assert!(node_ff.args.windows(2).any(|w| w == ["-map_metadata", "-1"]));
        assert!(node_ff.args.windows(2).any(|w| w == ["-c:v", "hevc_nvenc"]));
        assert!(node_ff.args.windows(2).any(|w| w == ["-gpu", "0"]));
    }

    #[test]
    fn plans_dv7_fel_baking_with_escaped_vpy_and_y4m_conversion() {
        let mut tools = all_tools();
        tools.insert(ToolKind::VsPipe, PathBuf::from(r"C:\tools\vs\Lib\site-packages\vapoursynth\vspipe.exe"));
        tools.insert(ToolKind::FelBaker, PathBuf::from(r"C:\tools\vs\plugins\felbaker.dll"));
        tools.insert(ToolKind::Ffms2, PathBuf::from(r"C:\tools\vs\plugins\ffms2.dll"));

        let graph = sample_graph();
        let spec = JobSpec {
            job_id: "fel_bake_plan".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\out\baked.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::ProcessHdr(HdrProcessingOp::BakeDv7FelTo81 {
                    backend: FelBakeEncoderBackend::NvEncC,
                    gpu_device_id: Some(0),
                    quality: 18.0,
                    preset: Some("P6".into()),
                    crop: VideoCropMode::None,
                    use_vs_resizer: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let opts = PlannerOptions::default();
        let planned = JobPlanner::plan(&spec, &[graph], &tools, &opts).unwrap();
        let vpy = planned.prep_files.iter().find(|f| f.path.extension().and_then(|e| e.to_str()) == Some("vpy")).expect("vpy script generated");
        assert!(vpy.content.contains("core.fel.Bake("));
        assert!(vpy.content.contains("core.fel.ToRGB("));
        assert!(vpy.content.contains("vs.YUV420P10"));
        assert!(!vpy.content.contains("core.felbaker."));
        assert!(!vpy.content.contains("r\""));

        let bake_node = planned.dag.nodes.iter().find(|n| n.id == "fel_bake_encode_op0").expect("bake node");
        assert_eq!(bake_node.resource, NodeResource::Gpu);
        assert!(bake_node.pipe_producer.as_ref().is_some_and(|p| p.tool == ToolKind::VsPipe));
        assert!(bake_node.args.windows(2).any(|w| w == ["--dolby-vision-profile", "8.1"]));
    }

    #[test]
    fn planner_appends_suffix_when_mux_or_demux_output_already_exists() {
        let root = std::env::temp_dir().join(format!(
            "nexmux_planner_col_{}",
            ScratchManager::generate_job_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let existing_mux = root.join("movie_muxed.mkv");
        std::fs::write(&existing_mux, b"existing").unwrap();

        let tools = all_tools();
        let graph = sample_graph();
        let mux_spec = JobSpec {
            job_id: "col_mux".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: existing_mux.clone(),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(root.clone()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned = JobPlanner::plan(&mux_spec, std::slice::from_ref(&graph), &tools, &PlannerOptions::default()).unwrap();
        let expected_mux = root.join("movie_muxed_2.mkv");
        assert_eq!(planned.dag.final_output_path.as_deref(), Some(expected_mux.as_path()));
        let last_node = planned.dag.nodes.last().unwrap();
        assert_eq!(last_node.expected_outputs, vec![expected_mux.clone()]);
        assert_eq!(
            last_node.atomic_commits,
            vec![(root.join("movie_muxed_2.part.mkv"), expected_mux)]
        );

        // Demux collision: existing sample_t00_video_eng.hevc -> sample_t00_video_eng_2.hevc
        let stem = graph.path.file_stem().unwrap().to_string_lossy().into_owned();
        let existing_demux = root.join(format!("{stem}_t00_video_und.hevc"));
        std::fs::write(&existing_demux, b"existing_hevc").unwrap();
        let demux_spec = JobSpec {
            job_id: "col_demux".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: root.clone(),
                filename_prefix: Some(stem.to_string()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars: Vec::new(),
            },
            scratch_dir: Some(root.clone()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Copy,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let demux_planned = JobPlanner::plan(&demux_spec, &[graph], &tools, &PlannerOptions::default()).unwrap();
        let expected_demux = root.join(format!("{stem}_t00_video_und_2.hevc"));
        assert!(demux_planned
            .dag
            .nodes
            .iter()
            .any(|n| n.expected_outputs.contains(&expected_demux)));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plans_advanced_hdr_combinations_and_independent_demux_sidecars() {
        let mut g = sample_graph();
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile7,
                codec_string: Some("dvhe.07.06".into()),
                enhancement_layer: Some(nexusmuxer_protocol::EnhancementLayerType::Fel),
                has_rpu: true,
                bl_signal_compatibility_id: Some(6),
            });
            v.hdr.has_hdr10_plus = true;
        }

        // 1. Combined DV P7 -> 8.1 + Strip HDR10+ runs in single pass with --drop-hdr10plus
        let combined_spec = JobSpec {
            job_id: "adv_dv_strip_h10p".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_adv.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
                    dolby_vision: DvProcessingMode::ConvertProfile {
                        target_profile: DvConvertTargetProfile::Profile81PreserveMapping,
                        crop_rpu: false,
                        explicit_crop: None,
                    },
                    hdr10_plus: Hdr10PlusProcessingMode::Strip,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned = JobPlanner::plan(
            &combined_spec,
            std::slice::from_ref(&g),
            &all_tools(),
            &PlannerOptions::default(),
        )
        .expect("combined DV + strip HDR10+ should plan");
        let conv_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.tool == ToolKind::DoviTool)
            .expect("expected dovi_tool node");
        assert!(conv_node.args.iter().any(|a| a == "--drop-hdr10plus"));
        assert!(conv_node.args.windows(2).any(|w| w == ["-m", "5"]));
        assert!(conv_node.pipe_producer.is_some());

        // 2. HDR10+ -> DV 8.1 with peak source and drop_hdr10_plus_after
        let gen_spec = JobSpec {
            job_id: "adv_h10p_to_dv".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_gen.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
                    dolby_vision: DvProcessingMode::Keep,
                    hdr10_plus: Hdr10PlusProcessingMode::ConvertToDv81 {
                        peak_source: nexusmuxer_protocol::Hdr10PlusPeakSource::MaxSclLuminance,
                        drop_hdr10_plus_after: true,
                    },
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_gen = JobPlanner::plan(
            &gen_spec,
            std::slice::from_ref(&g),
            &all_tools(),
            &PlannerOptions::default(),
        )
        .expect("HDR10+ -> DV 8.1 should plan");
        let gen_node = planned_gen
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "generate_rpu_op0")
            .expect("expected generate node");
        assert!(gen_node
            .args
            .windows(2)
            .any(|w| w == ["--hdr10plus-peak-source", "max-scl-luminance"]));
        let inj_node = planned_gen
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "inject_gen_rpu_op0")
            .expect("expected inject node");
        assert!(inj_node.args.iter().any(|a| a == "--drop-hdr10plus"));

        // 3. Independent Demux sidecars (parent video Dropped!) coalesce BL+EL into one dovi_tool demux pass
        let sidecar_spec = JobSpec {
            job_id: "demux_sidecars_only".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from("demux_sc"),
                filename_prefix: Some("sc".into()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars: vec![
                    DemuxSidecarSpec {
                        source_input_index: 0,
                        source_track_index: 0,
                        kind: DemuxSidecarKind::DolbyVisionBaseLayer,
                        filename_override: None,
                    },
                    DemuxSidecarSpec {
                        source_input_index: 0,
                        source_track_index: 0,
                        kind: DemuxSidecarKind::DolbyVisionEnhancementLayer,
                        filename_override: None,
                    },
                    DemuxSidecarSpec {
                        source_input_index: 0,
                        source_track_index: 0,
                        kind: DemuxSidecarKind::DolbyVisionRpu {
                            convert_to_81: true,
                            crop_rpu: true,
                        },
                        filename_override: None,
                    },
                ],
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::Drop,
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };
        let planned_sc =
            JobPlanner::plan(&sidecar_spec, &[g], &all_tools(), &PlannerOptions::default())
                .expect("independent demux sidecars should plan");
        assert!(planned_sc.dag.validate().is_ok());
        assert!(planned_sc
            .dag
            .nodes
            .iter()
            .any(|n| n.id == "demux_sidecar_dv_bl_el_in0_t0" && n.pipe_producer.is_some()));
        let rpu_sc = planned_sc
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "demux_sidecar_rpu_in0_t0")
            .expect("expected rpu sidecar node");
        assert!(rpu_sc.pipe_producer.is_some());
        assert!(rpu_sc.args.iter().any(|a| a == "-c"));
        assert!(rpu_sc.args.windows(2).any(|w| w == ["-m", "2"]));
    }

    #[test]
    fn gpu_transcode_fps_keep_duration_uses_forcecfr_and_fps_filter() {
        let mut g = sample_graph();
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.frame_rate = Some(Rational { num: 24, den: 1 });
        }

        let make_spec = |backend: VideoEncoderBackend| JobSpec {
            job_id: "fps_keep".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_keep60.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                        backend,
                        codec: TargetVideoCodec::Hevc,
                        gpu_device_id: Some(0),
                        rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                        preset: Some("P6".into()),
                        bit_depth: 10,
                        hdr_mode: VideoHdrEncodeMode::Sdr,
                        crop: VideoCropMode::None,
                        resize: None,
                        target_fps: Some(Rational { num: 60, den: 1 }),
                        fps_mode: VideoFpsChangeMode::KeepDuration,
                        preserve_audio_pitch: true,
                    }),
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 2,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let nv_plan = JobPlanner::plan(
            &make_spec(VideoEncoderBackend::NvEncC),
            std::slice::from_ref(&g),
            &all_tools(),
            &PlannerOptions::default(),
        )
        .unwrap();
        let nv_node = nv_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "nvencc_encode_op0")
            .unwrap();
        assert!(nv_node.args.windows(2).any(|w| w == ["--avsync", "forcecfr"]));
        assert!(nv_node.args.windows(2).any(|w| w == ["--fps", "60/1"]));
        assert!(!nv_plan
            .dag
            .nodes
            .iter()
            .any(|n| n.id.starts_with("audio_speed_transcode_")));
        let mkv = nv_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mkv_final")
            .unwrap();
        assert!(mkv
            .args
            .windows(2)
            .any(|w| w == ["--default-duration", "0:60/1fps"]));
        assert!(!mkv.args.iter().any(|a| a == "--sync"));

        let ff_plan = JobPlanner::plan(
            &make_spec(VideoEncoderBackend::FfmpegNvenc),
            std::slice::from_ref(&g),
            &all_tools(),
            &PlannerOptions::default(),
        )
        .unwrap();
        let ff_node = ff_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "ffmpeg_nvenc_op0")
            .unwrap();
        assert!(ff_node.args.windows(2).any(|w| w == ["-vf", "fps=60/1"]));
        assert!(!ff_node.args.iter().any(|a| a == "-enc_time_base"));
    }

    #[test]
    fn gpu_transcode_fps_change_duration_recalibrates_only_same_input_in_mkv() {
        let mut g0 = sample_graph();
        g0.duration_ms = Some(6_000_000);
        if let TrackDetails::Video(ref mut v) = g0.tracks[0].details {
            v.frame_rate = Some(Rational { num: 24, den: 1 });
        }
        g0.chapters = vec![nexusmuxer_protocol::Chapter {
            start_ms: 60_000,
            end_ms: None,
            title: "Chapter 1".into(),
            language: None,
        }];

        let mut g1 = sample_graph();
        g1.path = PathBuf::from("external.mkv");
        g1.tracks.truncate(2);
        g1.tracks[1].index = 1;
        g1.tracks[1].container_track_id = Some(1);

        let make_spec = |backend: VideoEncoderBackend| JobSpec {
            job_id: "fps_speed_mkv".into(),
            inputs: vec![g0.path.clone(), g1.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_48fps.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: true,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                        backend,
                        codec: TargetVideoCodec::Hevc,
                        gpu_device_id: Some(0),
                        rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                        preset: Some("P6".into()),
                        bit_depth: 10,
                        hdr_mode: VideoHdrEncodeMode::Sdr,
                        crop: VideoCropMode::None,
                        resize: None,
                        target_fps: Some(Rational { num: 48, den: 1 }),
                        fps_mode: VideoFpsChangeMode::ChangeDuration,
                        preserve_audio_pitch: true,
                    }),
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 2,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                // Companion audio from a SECOND external input must NOT be recalibrated.
                TrackOperation {
                    source_input_index: 1,
                    source_track_index: 1,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let nv_plan = JobPlanner::plan(
            &make_spec(VideoEncoderBackend::NvEncC),
            &[g0.clone(), g1.clone()],
            &all_tools(),
            &PlannerOptions::default(),
        )
        .unwrap();
        let nv_node = nv_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "nvencc_encode_op0")
            .unwrap();
        assert!(nv_node.args.windows(2).any(|w| w == ["--avsync", "cfr"]));
        assert!(nv_node.args.windows(2).any(|w| w == ["--fps", "48/1"]));
        assert_eq!(nv_node.duration_hint_ms, Some(3_000_000));

        let aud_node = nv_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "audio_speed_transcode_op1")
            .expect("audio from input #0 should be auto-recalibrated");
        assert!(aud_node
            .args
            .iter()
            .any(|a| a.contains("rubberband=tempo=2.000000000")));
        assert_eq!(aud_node.duration_hint_ms, Some(3_000_000));
        assert!(!nv_plan
            .dag
            .nodes
            .iter()
            .any(|n| n.id == "audio_speed_transcode_op3"));

        let mkv = nv_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mkv_final")
            .unwrap();
        assert!(mkv.args.windows(2).any(|w| w == ["--sync", "2:0,1/2"]));
        assert!(mkv
            .args
            .windows(2)
            .any(|w| w == ["--chapter-sync", "0,1/2"]));
        assert!(mkv
            .args
            .windows(2)
            .any(|w| w == ["--default-duration", "0:48/1fps"]));

        let ff_plan = JobPlanner::plan(
            &make_spec(VideoEncoderBackend::FfmpegNvenc),
            &[g0, g1],
            &all_tools(),
            &PlannerOptions::default(),
        )
        .unwrap();
        let ff_node = ff_plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "ffmpeg_nvenc_op0")
            .unwrap();
        assert!(ff_node
            .args
            .windows(2)
            .any(|w| w == ["-vf", "settb=1/48,setpts=N"]));
        assert!(ff_node
            .args
            .windows(2)
            .any(|w| w == ["-enc_time_base", "1/48"]));
        assert!(ff_node
            .args
            .windows(2)
            .any(|w| w == ["-fps_mode", "passthrough"]));
        assert!(ff_node
            .args
            .windows(2)
            .any(|w| w == ["-bsf:v", "hevc_metadata=tick_rate=48/1:num_ticks_poc_diff_one=1"]));
    }

    #[test]
    fn gpu_transcode_fps_change_duration_in_mp4_retimes_text_subtitles_and_chapters() {
        let mut g = sample_graph();
        g.duration_ms = Some(120_000);
        if let TrackDetails::Video(ref mut v) = g.tracks[0].details {
            v.frame_rate = Some(Rational { num: 24, den: 1 });
        }
        g.tracks[2] = Track {
            index: 2,
            container_track_id: Some(2),
            ffprobe_stream_index: Some(2),
            kind: TrackKind::Subtitle,
            codec_id: "S_TEXT/UTF8".into(),
            codec_name: "SubRip".into(),
            language: Some("eng".into()),
            title: None,
            is_default: false,
            is_forced: false,
            flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
            delay_ms: 0,
            bitrate_bps: None,
            details: TrackDetails::Subtitle(SubtitleTrackDetails {
                is_graphical: false,
                format: SubtitleFormat::Srt,
            }),
            mediainfo_text: None,
        };
        g.chapters = vec![
            nexusmuxer_protocol::Chapter {
                start_ms: 0,
                end_ms: Some(60_000),
                title: "Part 1".into(),
                language: None,
            },
            nexusmuxer_protocol::Chapter {
                start_ms: 60_000,
                end_ms: Some(120_000),
                title: "Part 2".into(),
                language: None,
            },
        ];

        let spec = JobSpec {
            job_id: "fps_speed_mp4".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out_48fps.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: true,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(std::env::temp_dir()),
            track_ops: vec![
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                        backend: VideoEncoderBackend::NvEncC,
                        codec: TargetVideoCodec::Hevc,
                        gpu_device_id: Some(0),
                        rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                        preset: Some("P6".into()),
                        bit_depth: 10,
                        hdr_mode: VideoHdrEncodeMode::Sdr,
                        crop: VideoCropMode::None,
                        resize: None,
                        target_fps: Some(Rational { num: 48, den: 1 }),
                        fps_mode: VideoFpsChangeMode::ChangeDuration,
                        preserve_audio_pitch: false,
                    }),
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 2,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let plan = JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        let sub_node = plan
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "subtitle_retime_op2")
            .expect("text subtitle should be retimed via seconv for MP4");
        assert!(sub_node
            .args
            .iter()
            .any(|a| a == "--change-speed:200.000000"));
        let chap_file = plan
            .prep_files
            .iter()
            .find(|f| f.path.file_name().and_then(|n| n.to_str()) == Some("chapters_ffmeta.txt"))
            .expect("expected scaled chapters_ffmeta.txt");
        assert!(chap_file.content.contains("START=30000"));
        assert!(chap_file.content.contains("END=60000"));
    }

    fn make_mp4_tx3g_test_graph() -> MediaGraph {
        MediaGraph {
            path: PathBuf::from(r"D:\Video\dv_tx3g.mp4"),
            container: ContainerFormat::Mp4,
            file_size_bytes: 5_000_000_000,
            duration_ms: Some(120_000),
            overall_bitrate_bps: None,
            title: None,
            tracks: vec![
                Track {
                    index: 0,
                    container_track_id: Some(0),
                    ffprobe_stream_index: Some(0),
                    kind: TrackKind::Video,
                    codec_id: "hvc1".into(),
                    codec_name: "HEVC".into(),
                    language: Some("und".into()),
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Video(VideoTrackDetails {
                        width: 3840,
                        height: 2160,
                        frame_rate: Some(Rational {
                            num: 24000,
                            den: 1001,
                        }),
                        bit_depth: Some(10),
                        color_primaries: Some("bt2020".into()),
                        transfer_characteristics: Some("smpte2084".into()),
                        matrix_coefficients: Some("bt2020nc".into()),
                        hdr: HdrInfo {
                            dolby_vision: Some(DolbyVisionInfo {
                                profile: DolbyVisionProfile::Profile8_1,
                                codec_string: Some("dvhe.08.06".into()),
                                enhancement_layer: None,
                                has_rpu: true,
                                bl_signal_compatibility_id: Some(1),
                            }),
                            has_hdr10_plus: true,
                            is_hdr10: true,
                            ..HdrInfo::default()
                        },
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 1,
                    container_track_id: Some(1),
                    ffprobe_stream_index: Some(1),
                    kind: TrackKind::Audio,
                    codec_id: "ec-3".into(),
                    codec_name: "E-AC-3".into(),
                    language: Some("ita".into()),
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Audio(AudioTrackDetails {
                        channels: 6,
                        channel_layout: Some("5.1".into()),
                        sample_rate_hz: Some(48_000),
                        is_lossless: false,
                        has_atmos: true,
                        has_dts_x: false,
                        dialnorm_db: None,
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 2,
                    container_track_id: Some(2),
                    ffprobe_stream_index: Some(2),
                    kind: TrackKind::Audio,
                    codec_id: "ec-3".into(),
                    codec_name: "E-AC-3".into(),
                    language: Some("eng".into()),
                    title: None,
                    is_default: false,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Audio(AudioTrackDetails {
                        channels: 6,
                        channel_layout: Some("5.1".into()),
                        sample_rate_hz: Some(48_000),
                        is_lossless: false,
                        has_atmos: true,
                        has_dts_x: false,
                        dialnorm_db: None,
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 3,
                    container_track_id: Some(3),
                    ffprobe_stream_index: Some(3),
                    kind: TrackKind::Subtitle,
                    codec_id: "tx3g".into(),
                    codec_name: "Timed Text".into(),
                    language: Some("ita".into()),
                    title: None,
                    is_default: false,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Subtitle(SubtitleTrackDetails {
                        is_graphical: false,
                        format: SubtitleFormat::Ttxt,
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 4,
                    container_track_id: Some(4),
                    ffprobe_stream_index: Some(4),
                    kind: TrackKind::Subtitle,
                    codec_id: "tx3g".into(),
                    codec_name: "Timed Text".into(),
                    language: Some("eng".into()),
                    title: None,
                    is_default: false,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Subtitle(SubtitleTrackDetails {
                        is_graphical: false,
                        format: SubtitleFormat::Ttxt,
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 5,
                    container_track_id: Some(5),
                    ffprobe_stream_index: Some(5),
                    kind: TrackKind::Subtitle,
                    codec_id: "tx3g".into(),
                    codec_name: "Timed Text".into(),
                    language: Some("fra".into()),
                    title: None,
                    is_default: false,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Subtitle(SubtitleTrackDetails {
                        is_graphical: false,
                        format: SubtitleFormat::Ttxt,
                    }),
                    mediainfo_text: None,
                },
            ],
            chapters: Vec::new(),
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        }
    }

    #[test]
    fn mp4_dv_mp4box_copy_extracts_tx3g_subtitles_as_srt_in_singlepass_ffmpeg() {
        let g = make_mp4_tx3g_test_graph();
        let spec = JobSpec {
            job_id: "j_mp4_tx3g".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv_tx3g_out.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![0, 2, 3]
                .into_iter()
                .map(|idx| TrackOperation {
                    source_input_index: 0,
                    source_track_index: idx,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                })
                .collect(),
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        let demux = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "ffmpeg_demux_singlepass_0")
            .expect("expected coalesced single-pass ffmpeg demux node");
        assert!(demux.args.iter().all(|a| !a.ends_with(".ttxt")));
        let sub_pos = demux
            .args
            .iter()
            .position(|a| a == "0:3")
            .expect("expected subtitle map 0:3");
        assert_eq!(
            &demux.args[sub_pos + 1..sub_pos + 5],
            &["-c:s", "srt", "-f", "srt"]
        );
        assert!(demux.args[sub_pos + 5].ends_with(".part.srt"));

        let mp4_node = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mp4_final")
            .unwrap();
        assert_eq!(mp4_node.tool, ToolKind::Mp4Box);
        assert!(mp4_node.args.iter().any(|a| a.contains("demux_in0_t3.srt")));
    }

    #[test]
    fn mp4_to_mkv_copy_uses_mkvmerge_track_ids() {
        let g = make_mp4_tx3g_test_graph();
        let spec = JobSpec {
            job_id: "j_mp4_to_mkv".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv_tx3g_out.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![0, 2, 3, 4, 5]
                .into_iter()
                .map(|idx| TrackOperation {
                    source_input_index: 0,
                    source_track_index: idx,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                })
                .collect(),
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        assert_eq!(planned.dag.nodes.len(), 1);
        let mkv = &planned.dag.nodes[0];
        assert_eq!(mkv.id, "mux_mkv_final");
        let arg_after = |flag: &str| -> &str {
            let pos = mkv.args.iter().position(|a| a == flag).unwrap();
            mkv.args[pos + 1].as_str()
        };
        assert_eq!(arg_after("--video-tracks"), "0");
        assert_eq!(arg_after("--audio-tracks"), "2");
        assert_eq!(arg_after("--subtitle-tracks"), "3,4,5");
    }

    #[test]
    fn mkv_copy_extracts_track_via_ffmpeg_when_container_track_id_is_none() {
        let mut g = make_mp4_tx3g_test_graph();
        g.tracks[3].container_track_id = None;

        let spec = JobSpec {
            job_id: "j_mkv_fallback_extract".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv_tx3g_fallback.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![0, 2, 3]
                .into_iter()
                .map(|idx| TrackOperation {
                    source_input_index: 0,
                    source_track_index: idx,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                })
                .collect(),
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        let ff_demux = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.tool == ToolKind::Ffmpeg && n.id.starts_with("demux_in0_t3_"))
            .expect("track without container_track_id should be extracted via ffmpeg");
        assert!(ff_demux.args.iter().any(|a| a == "srt"));

        let mkv = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mkv_final")
            .unwrap();
        assert!(mkv.depends_on.contains(&ff_demux.id));
        assert!(mkv.args.iter().any(|a| a.ends_with("demux_in0_t3.srt")));
        assert!(mkv.args.iter().any(|a| a == "--no-subtitles"));
    }

    #[test]
    fn plans_cpu_x265_10bit_with_dv_and_hdr10plus_injection() {
        let g = make_mp4_tx3g_test_graph();
        let spec = JobSpec {
            job_id: "j_cpu_x265".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\x265_out.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend: VideoEncoderBackend::FfmpegCpu,
                    codec: TargetVideoCodec::Hevc,
                    gpu_device_id: None,
                    rate_control: VideoRateControl::ConstantQuality { value: 18.0 },
                    preset: Some("slow".into()),
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::PreserveDynamicHdr,
                    crop: VideoCropMode::None,
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        assert!(planned.dag.validate().is_ok());

        let enc = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "ffmpeg_cpu_op0")
            .expect("expected CPU x265 node");
        assert_eq!(enc.resource, NodeResource::CpuIo);
        assert!(enc.args.iter().any(|a| a == "libx265"));
        assert!(enc.args.iter().any(|a| a == "yuv420p10le"));
        assert!(enc.args.iter().any(|a| a == "-crf"));
        assert!(enc.args.iter().any(|a| a == "slow"));
        assert!(enc
            .args
            .iter()
            .any(|a| a.contains("hdr10=1:hdr10-opt=1:")));

        let rpu_inj = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "x265_inject_rpu_op0")
            .expect("expected RPU injection node");
        assert_eq!(rpu_inj.tool, ToolKind::DoviTool);
        assert!(rpu_inj.depends_on.contains(&"ffmpeg_cpu_op0".into()));
        assert!(rpu_inj.depends_on.contains(&"x265_extract_rpu_op0".into()));

        let h10p_inj = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "x265_inject_hdr10plus_op0")
            .expect("expected HDR10+ injection node");
        assert_eq!(h10p_inj.tool, ToolKind::Hdr10PlusTool);
        assert!(h10p_inj
            .depends_on
            .contains(&"x265_inject_rpu_op0".into()));
        assert!(h10p_inj
            .depends_on
            .contains(&"x265_extract_hdr10plus_op0".into()));

        let mkv = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "mux_mkv_final")
            .unwrap();
        assert!(mkv.depends_on.contains(&"x265_inject_hdr10plus_op0".into()));
    }

    #[test]
    fn plans_cpu_x264_8bit_sdr() {
        let g = make_mp4_tx3g_test_graph();
        let spec = JobSpec {
            job_id: "j_cpu_x264".into(),
            inputs: vec![g.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\x264_out.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend: VideoEncoderBackend::FfmpegCpu,
                    codec: TargetVideoCodec::H264,
                    gpu_device_id: None,
                    rate_control: VideoRateControl::ConstantQuality { value: 19.0 },
                    preset: Some("medium".into()),
                    bit_depth: 8,
                    hdr_mode: VideoHdrEncodeMode::Sdr,
                    crop: VideoCropMode::None,
                    resize: None,
                    target_fps: None,
                    fps_mode: VideoFpsChangeMode::KeepDuration,
                    preserve_audio_pitch: true,
                }),
                override_language: None,
                override_title: None,
                set_default: None,
                set_forced: None,
                set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                delay_ms_override: None,
                frame_rate_override: None,
                demux_filename_override: None,
            }],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        let planned =
            JobPlanner::plan(&spec, &[g], &all_tools(), &PlannerOptions::default()).unwrap();
        assert!(planned.dag.validate().is_ok());

        let enc = planned
            .dag
            .nodes
            .iter()
            .find(|n| n.id == "ffmpeg_cpu_op0")
            .expect("expected CPU x264 node");
        assert_eq!(enc.resource, NodeResource::CpuIo);
        assert!(enc.args.iter().any(|a| a == "libx264"));
        assert!(enc.args.iter().any(|a| a == "yuv420p"));
        assert!(enc.args.iter().any(|a| a == "high"));
        assert!(enc.args.iter().any(|a| a == "-crf"));
        assert!(!planned
            .dag
            .nodes
            .iter()
            .any(|n| n.id.contains("x265_inject")));
    }

    #[test]
    fn clamps_video_quality_and_bitrate_defensively_across_encoders() {
        let g = sample_graph();
        let make_plan = |backend: VideoEncoderBackend,
                         codec: TargetVideoCodec,
                         rate_control: VideoRateControl| {
            let spec = JobSpec {
                job_id: "j_clamp".into(),
                inputs: vec![g.path.clone()],
                output: JobOutputMode::Mux {
                    output_path: PathBuf::from(r"D:\Video\clamp_out.mkv"),
                    target_container: ContainerFormat::Matroska,
                    title: None,
                    keep_chapters: false,
                    keep_attachments: false,
                    external_chapters_input: None,
                    mp4_faststart: false,
                    mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
                },
                scratch_dir: Some(std::env::temp_dir()),
                track_ops: vec![TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                        backend,
                        codec,
                        gpu_device_id: Some(0),
                        rate_control,
                        preset: None,
                        bit_depth: 10,
                        hdr_mode: VideoHdrEncodeMode::Hdr10Only,
                        crop: VideoCropMode::None,
                        resize: None,
                        target_fps: None,
                        fps_mode: VideoFpsChangeMode::KeepDuration,
                        preserve_audio_pitch: true,
                    }),
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                }],
                cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
                verify_output: false,
            };
            JobPlanner::plan(&spec, std::slice::from_ref(&g), &all_tools(), &PlannerOptions::default())
                .expect("plan should succeed")
        };

        let flag_value = |plan: &PlannedJob, node_id: &str, flag: &str| -> String {
            let node = plan.dag.nodes.iter().find(|n| n.id == node_id).unwrap();
            node.args
                .windows(2)
                .find(|w| w[0] == flag)
                .unwrap_or_else(|| panic!("missing flag {flag} in {:?}", node.args))[1]
                .clone()
        };

        // NVEncC
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::NvEncC, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 151.0 }), "nvencc_encode_op0", "--qvbr"), "51.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::NvEncC, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 60.0 }), "nvencc_encode_op0", "--qvbr"), "60.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::NvEncC, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 151.0 }), "nvencc_encode_op0", "--qvbr"), "63.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::NvEncC, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 0 }), "nvencc_encode_op0", "--vbr"), "1");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::NvEncC, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 85000 }), "nvencc_encode_op0", "--vbr"), "85000");

        // FFmpeg NVENC
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegNvenc, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 151.0 }), "ffmpeg_nvenc_op0", "-cq"), "51.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegNvenc, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 151.0 }), "ffmpeg_nvenc_op0", "-cq"), "63.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegNvenc, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 0 }), "ffmpeg_nvenc_op0", "-b:v"), "1k");

        // QSVEncC & FFmpeg QSV
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::QsvEncC, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 0.0 }), "qsvencc_encode_op0", "--icq"), "1");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::QsvEncC, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 151.0 }), "qsvencc_encode_op0", "--icq"), "51");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegQsv, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 0.0 }), "ffmpeg_qsv_op0", "-global_quality"), "1");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegQsv, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 151.0 }), "ffmpeg_qsv_op0", "-global_quality"), "51");

        // FfmpegCpu
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: -5.0 }), "ffmpeg_cpu_op0", "-crf"), "0.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 151.0 }), "ffmpeg_cpu_op0", "-crf"), "51.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: f32::NAN }), "ffmpeg_cpu_op0", "-crf"), "20.0");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 0 }), "ffmpeg_cpu_op0", "-b:v"), "1k");
        assert_eq!(flag_value(&make_plan(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 85000 }), "ffmpeg_cpu_op0", "-b:v"), "85000k");

        // FEL bake backends
        let make_fel_plan = |backend: FelBakeEncoderBackend, quality: f32| {
            let spec = JobSpec {
                job_id: "j_fel_clamp".into(),
                inputs: vec![g.path.clone()],
                output: JobOutputMode::Mux {
                    output_path: PathBuf::from(r"D:\Video\fel_clamp_out.mkv"),
                    target_container: ContainerFormat::Matroska,
                    title: None,
                    keep_chapters: false,
                    keep_attachments: false,
                    external_chapters_input: None,
                    mp4_faststart: false,
                    mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
                },
                scratch_dir: Some(std::env::temp_dir()),
                track_ops: vec![TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::ProcessHdr(HdrProcessingOp::BakeDv7FelTo81 {
                        backend,
                        gpu_device_id: None,
                        quality,
                        preset: None,
                        crop: VideoCropMode::None,
                        use_vs_resizer: true,
                    }),
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                }],
                cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
                verify_output: false,
            };
            JobPlanner::plan(&spec, std::slice::from_ref(&g), &all_tools(), &PlannerOptions::default())
                .expect("FEL plan should succeed")
        };

        assert_eq!(flag_value(&make_fel_plan(FelBakeEncoderBackend::QsvEncC, 0.0), "fel_bake_encode_op0", "--icq"), "1");
        assert_eq!(flag_value(&make_fel_plan(FelBakeEncoderBackend::NvEncC, 151.0), "fel_bake_encode_op0", "--qvbr"), "51.0");
        assert_eq!(flag_value(&make_fel_plan(FelBakeEncoderBackend::X265, 151.0), "fel_bake_x265_op0", "-crf"), "51.0");
    }

    #[test]
    fn plans_subtitle_conversions_for_all_five_formats_and_scratch_fallback() {
        let fake_root = std::env::temp_dir().join(format!(
            "nexmux_sub5_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let tools_dir = fake_root.join("tools");
        let vs_dir = tools_dir.join("vs");
        let ocr_dir = tools_dir.join("ocr");
        let models_dir = ocr_dir.join("models");
        let se_dir = tools_dir.join("subtitleedit");
        std::fs::create_dir_all(&vs_dir).unwrap();
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::create_dir_all(&se_dir).unwrap();
        std::fs::write(vs_dir.join("python.exe"), b"").unwrap();
        std::fs::write(ocr_dir.join("nexmux_ocr.py"), b"").unwrap();
        std::fs::write(models_dir.join("ch_PP-OCRv5_det_mobile.onnx"), b"").unwrap();
        let se_exe = se_dir.join("seconv.exe");
        std::fs::write(&se_exe, b"").unwrap();
        let mut tools = all_tools();
        tools.insert(ToolKind::SubtitleEdit, se_exe);

        let make_sub_plan = |is_graphical: bool, fmt: SubtitleFormat, target: TargetSubtitleFormat, policy: CleanupPolicy| {
            let mut g = sample_graph();
            g.tracks[2].codec_id = if is_graphical { "S_HDMV/PGS" } else { "S_TEXT/UTF8" }.into();
            g.tracks[2].codec_name = if is_graphical { "HDMV PGS" } else { "SubRip" }.into();
            g.tracks[2].details = TrackDetails::Subtitle(SubtitleTrackDetails {
                is_graphical,
                format: fmt,
            });

            let spec = JobSpec {
                job_id: "sub_conv_ut".into(),
                inputs: vec![g.path.clone()],
                output: JobOutputMode::Mux {
                    output_path: PathBuf::from(r"D:\Out\movie_muxed.mkv"),
                    target_container: ContainerFormat::Matroska,
                    title: None,
                    keep_chapters: false,
                    keep_attachments: false,
                    external_chapters_input: None,
                    mp4_faststart: false,
                    mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
                },
                scratch_dir: None,
                track_ops: vec![TrackOperation {
                    source_input_index: 0,
                    source_track_index: 2,
                    action: TrackAction::OcrSubtitle(SubtitleOcrSpec {
                        target_format: target,
                        language: Some("eng".into()),
                        fix_common_errors: true,
                        ..Default::default()
                    }),
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                }],
                cleanup_policy: policy,
                verify_output: false,
            };
            JobPlanner::plan(&spec, &[g], &tools, &PlannerOptions::default())
                .expect("subtitle conversion plan should succeed")
        };

        // SRT -> SUP (bluraysup, capped to 1920x1080, no OCR engine, no FCE)
        let srt_sup = make_sub_plan(false, SubtitleFormat::Srt, TargetSubtitleFormat::Sup, CleanupPolicy::AlwaysDelete);
        let sup_node = srt_sup.dag.nodes.iter().find(|n| n.id == "subtitle_ocr_op0").unwrap();
        assert_eq!(sup_node.args[1], "bluraysup");
        assert!(sup_node.args.iter().any(|a| a == "--resolution:1920x1080"));
        assert!(!sup_node.args.iter().any(|a| a.starts_with("--ocr-engine:")));
        assert!(!sup_node.args.iter().any(|a| a == "--fix-common-errors"));
        assert!(sup_node.args.iter().any(|a| a.contains(r"ocr_op0\out")));

        // SRT -> VobSub (vobsub, commits both .sub and .idx, passes .idx to mkvmerge)
        let srt_vob = make_sub_plan(false, SubtitleFormat::Srt, TargetSubtitleFormat::VobSub, CleanupPolicy::DeleteOnSuccessKeepOnError);
        assert_eq!(srt_vob.dag.scratch_root, PathBuf::from(r"D:\Out"));
        let vob_node = srt_vob.dag.nodes.iter().find(|n| n.id == "subtitle_ocr_op0").unwrap();
        assert_eq!(vob_node.args[1], "vobsub");
        assert_eq!(vob_node.atomic_commits.len(), 2);
        let mux_node = srt_vob.dag.nodes.iter().find(|n| n.id == "mux_mkv_final").unwrap();
        assert!(mux_node.args.iter().any(|a| a.ends_with(".idx")));
        assert!(!vob_node.args.iter().any(|a| a.starts_with("--ocr-engine:")));

        // PGS -> VobSub (bitmap-to-bitmap, no OCR engine, no FCE)
        let pgs_vob = make_sub_plan(true, SubtitleFormat::Pgs, TargetSubtitleFormat::VobSub, CleanupPolicy::AlwaysDelete);
        let pgs_vob_node = pgs_vob.dag.nodes.iter().find(|n| n.id == "subtitle_ocr_op0").unwrap();
        assert_eq!(pgs_vob_node.args[1], "vobsub");
        assert!(!pgs_vob_node.args.iter().any(|a| a.starts_with("--ocr-engine:")));
        assert!(!pgs_vob_node.args.iter().any(|a| a == "--fix-common-errors"));

        // PGS -> SRT (picture -> text uses unified local OCR runner + seconv FCE post-process)
        let pgs_srt = make_sub_plan(true, SubtitleFormat::Pgs, TargetSubtitleFormat::Srt, CleanupPolicy::AlwaysDelete);
        let pgs_srt_node = pgs_srt.dag.nodes.iter().find(|n| n.id == "subtitle_ocr_op0").unwrap();
        assert!(pgs_srt_node.args.iter().any(|a| a == "--engine"));
        assert!(pgs_srt_node.args.iter().any(|a| a == "paddle"));
        assert!(!pgs_srt_node.args.iter().any(|a| a.contains("nocr")));
        let pgs_post_node = pgs_srt.dag.nodes.iter().find(|n| n.id == "subtitle_post_op0").unwrap();
        assert_eq!(pgs_post_node.args[1], "SubRip");
        assert!(pgs_post_node.args.iter().any(|a| a == "--fix-common-errors"));
        let _ = std::fs::remove_dir_all(&fake_root);
    }

    #[test]
    fn explicit_attachment_ops_control_mkv_mp4_and_demux() {
        let mut g_mkv = sample_graph();
        g_mkv.attachments_count = 2;
        g_mkv.tracks.push(Track {
            index: 3,
            container_track_id: Some(1),
            ffprobe_stream_index: None,
            kind: TrackKind::Attachment,
            codec_id: "image/jpeg".into(),
            codec_name: "JPEG".into(),
            language: None,
            title: Some("cover.jpg".into()),
            is_default: false,
            is_forced: false,
            flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
            delay_ms: 0,
            bitrate_bps: None,
            details: TrackDetails::Attachment(nexusmuxer_protocol::AttachmentTrackDetails {
                file_name: "cover.jpg".into(),
                mime_type: Some("image/jpeg".into()),
                size_bytes: Some(1024),
                description: None,
                is_cover_art: true,
                width: Some(600),
                height: Some(900),
            }),
            mediainfo_text: None,
        });
        g_mkv.tracks.push(Track {
            index: 4,
            container_track_id: Some(2),
            ffprobe_stream_index: None,
            kind: TrackKind::Attachment,
            codec_id: "application/x-truetype-font".into(),
            codec_name: "TrueType Font".into(),
            language: None,
            title: Some("font.ttf".into()),
            is_default: false,
            is_forced: false,
            flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
            delay_ms: 0,
            bitrate_bps: None,
            details: TrackDetails::Attachment(nexusmuxer_protocol::AttachmentTrackDetails {
                file_name: "font.ttf".into(),
                mime_type: Some("application/x-truetype-font".into()),
                size_bytes: Some(2048),
                description: None,
                is_cover_art: false,
                width: None,
                height: None,
            }),
            mediainfo_text: None,
        });

        let base_op = |idx: u32, action: TrackAction| TrackOperation {
            source_input_index: 0,
            source_track_index: idx,
            action,
            override_language: None,
            override_title: None,
            set_default: None,
            set_forced: None,
            set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
            delay_ms_override: None,
            frame_rate_override: None,
            demux_filename_override: None,
        };

        // 1. Selective MKV mux: keep cover (id=1), drop font (id=2)
        let mkv_sel_spec = JobSpec {
            job_id: "att_mkv_sel".into(),
            inputs: vec![g_mkv.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Out\sel.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![
                base_op(0, TrackAction::Copy),
                base_op(3, TrackAction::Copy),
                base_op(4, TrackAction::Drop),
            ],
            cleanup_policy: CleanupPolicy::AlwaysDelete,
            verify_output: true,
        };
        let mkv_sel = JobPlanner::plan(&mkv_sel_spec, &[g_mkv.clone()], &all_tools(), &PlannerOptions::default())
            .expect("selective mkv attachment plan");
        let mux_node = mkv_sel.dag.nodes.iter().find(|n| n.id == "mux_mkv_final").unwrap();
        let att_pos = mux_node.args.iter().position(|a| a == "--attachments").unwrap();
        assert_eq!(mux_node.args[att_pos + 1], "1");

        // 2. Drop all attachments explicitly in MKV mux -> --no-attachments
        let mkv_drop_spec = JobSpec {
            job_id: "att_mkv_drop".into(),
            track_ops: vec![
                base_op(0, TrackAction::Copy),
                base_op(3, TrackAction::Drop),
                base_op(4, TrackAction::Drop),
            ],
            ..mkv_sel_spec.clone()
        };
        let mkv_drop = JobPlanner::plan(&mkv_drop_spec, &[g_mkv.clone()], &all_tools(), &PlannerOptions::default())
            .expect("drop mkv attachment plan");
        let drop_node = mkv_drop.dag.nodes.iter().find(|n| n.id == "mux_mkv_final").unwrap();
        assert!(drop_node.args.iter().any(|a| a == "--no-attachments"));
        assert!(!drop_node.args.iter().any(|a| a == "--attachments"));

        // 3. Demux MKV attachment explicitly -> mkvextract attachments 1:...cover.jpg
        let demux_spec = JobSpec {
            job_id: "att_demux".into(),
            inputs: vec![g_mkv.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from(r"D:\Out\demux"),
                filename_prefix: None,
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars: Vec::new(),
            },
            scratch_dir: None,
            track_ops: vec![base_op(3, TrackAction::Copy)],
            cleanup_policy: CleanupPolicy::AlwaysDelete,
            verify_output: true,
        };
        let demux_plan = JobPlanner::plan(&demux_spec, &[g_mkv], &all_tools(), &PlannerOptions::default())
            .expect("demux attachment plan");
        let d_node = demux_plan.dag.nodes.iter().find(|n| n.tool == ToolKind::MkvExtract).unwrap();
        assert!(d_node.args.iter().any(|a| a == "attachments"));
        assert!(d_node.args.iter().any(|a| a.starts_with("1:") && a.contains("cover") && a.ends_with(".jpg")));
        assert!(d_node.atomic_commits[0].1.ends_with("cover.jpg"));

        // 4. MP4 cover art preserved via FFmpeg -disposition:v:N attached_pic
        let mut g_mp4 = sample_graph();
        g_mp4.path = PathBuf::from(r"D:\In\movie.mp4");
        g_mp4.container = ContainerFormat::Mp4;
        g_mp4.tracks.push(Track {
            index: 3,
            container_track_id: Some(9),
            ffprobe_stream_index: Some(9),
            kind: TrackKind::Attachment,
            codec_id: "image/jpeg".into(),
            codec_name: "JPEG".into(),
            language: None,
            title: Some("cover.jpg".into()),
            is_default: false,
            is_forced: false,
            flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
            delay_ms: 0,
            bitrate_bps: None,
            details: TrackDetails::Attachment(nexusmuxer_protocol::AttachmentTrackDetails {
                file_name: "cover.jpg".into(),
                mime_type: Some("image/jpeg".into()),
                size_bytes: None,
                description: None,
                is_cover_art: true,
                width: Some(600),
                height: Some(900),
            }),
            mediainfo_text: None,
        });
        let mp4_spec = JobSpec {
            job_id: "att_mp4_cover".into(),
            inputs: vec![g_mp4.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Out\with_cover.mp4"),
                target_container: ContainerFormat::Mp4,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: None,
            track_ops: vec![
                base_op(0, TrackAction::Copy),
                base_op(3, TrackAction::Copy),
            ],
            cleanup_policy: CleanupPolicy::AlwaysDelete,
            verify_output: true,
        };
        let mp4_plan = JobPlanner::plan(&mp4_spec, &[g_mp4], &all_tools(), &PlannerOptions::default())
            .expect("mp4 cover art plan");
        let mp4_node = mp4_plan.dag.nodes.iter().find(|n| n.id == "mux_mp4_final").unwrap();
        assert!(mp4_node.args.iter().any(|a| a == "attached_pic"));
    }
}
