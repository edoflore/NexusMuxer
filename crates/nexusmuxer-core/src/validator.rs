use crate::scratch::{
    resolve_effective_scratch_root, resolve_unique_dir_path, resolve_unique_file_path,
};
use nexusmuxer_protocol::{
    AudioTranscodeSpec, ContainerFormat, DemuxSidecarKind, DolbyVisionProfile, DvConvertTargetProfile,
    DvProcessingMode, FelBakeEncoderBackend, HardwareCapabilities, Hdr10PlusProcessingMode,
    HdrProcessingOp, IssueSeverity, JobOutputMode, JobSpec, MediaGraph, OcrEngineKind, Rational,
    TargetAudioCodec, TargetSubtitleFormat, TargetVideoCodec, ToolKind, Track, TrackAction,
    TrackDetails, TrackKind, ValidationIssue, ValidationReport, VideoEncoderBackend,
    VideoFpsChangeMode, VideoHdrEncodeMode, VideoRateControl, VideoTranscodeSpec,
};
use nexusmuxer_win32::free_disk_space_bytes;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Additional safety margin for free disk space checks (512 MiB).
const DISK_SAFETY_MARGIN_BYTES: u64 = 512 * 1024 * 1024;

pub struct JobValidator;

impl JobValidator {
    /// Performs full pre-flight validation of a `JobSpec` before spawning any process:
    /// checks track consistency, container/codec compatibility, external tool availability,
    /// GPU capabilities (NVIDIA / Intel QSV / AMD AMF), and available disk space on scratch and output volumes.
    pub fn validate(
        spec: &JobSpec,
        graphs: &[MediaGraph],
        tool_paths: &HashMap<ToolKind, PathBuf>,
        hardware: &HardwareCapabilities,
        default_scratch_root: &Path,
    ) -> ValidationReport {
        Self::validate_with_options(spec, graphs, tool_paths, hardware, default_scratch_root, true)
    }

    pub fn validate_with_options(
        spec: &JobSpec,
        graphs: &[MediaGraph],
        tool_paths: &HashMap<ToolKind, PathBuf>,
        hardware: &HardwareCapabilities,
        default_scratch_root: &Path,
        enable_streaming_pipe: bool,
    ) -> ValidationReport {
        let mut issues = Vec::new();
        let mut required_tools: HashSet<ToolKind> = HashSet::new();

        if spec.inputs.is_empty() {
            push_issue(
                &mut issues,
                IssueSeverity::Error,
                "NO_INPUTS",
                "No source files specified in the job.",
                Some("Add at least one container (.mkv/.mp4/.ts) or elementary stream to `inputs`."),
            );
            return build_report(issues, 0, 0);
        }

        if spec.inputs.len() != graphs.len() {
            push_issue(
                &mut issues,
                IssueSeverity::Error,
                "GRAPH_COUNT_MISMATCH",
                format!(
                    "MediaGraph count ({}) does not match input count ({}).",
                    graphs.len(),
                    spec.inputs.len()
                ),
                Some("Ensure `MediaInspector::inspect` has been run on all inputs."),
            );
            return build_report(issues, 0, 0);
        }

        let mut has_effective_demux_extras = false;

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
        let mp4_decision = crate::planner::resolve_mp4_muxer_decision(spec, graphs);
        let mp4_uses_mp4box = mp4_decision.use_mp4box;

        // Check tools required by the output container/mode
        match &spec.output {
            JobOutputMode::Mux {
                target_container,
                external_chapters_input,
                ..
            } => {
                match target_container {
                    ContainerFormat::Matroska | ContainerFormat::WebM => {
                        required_tools.insert(ToolKind::MkvMerge);
                    }
                    ContainerFormat::Mp4 | ContainerFormat::Mov => {
                        if mp4_uses_mp4box {
                            required_tools.insert(ToolKind::Mp4Box);
                        } else {
                            required_tools.insert(ToolKind::Ffmpeg);
                        }
                        if let Some(reason) = &mp4_decision.fallback_reason {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Info,
                                "MP4_DV_FAST_REMUX_FALLBACK",
                                reason.clone(),
                                None,
                            );
                        } else if mp4_decision.ffmpeg_dv_fast_remux_active {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Info,
                                "MP4_DV_FAST_REMUX_ACTIVE",
                                "MP4 Fast Remux (FFmpeg single-pass) active for Dolby Vision: skips intermediate elementary demux and MP4Box temps; automatic post-mux dvcC/dvvC and HDR verification will run upon completion.",
                                Some("Switch MP4 Dolby Vision muxer to MP4Box if a target hardware player requires maximum compatibility."),
                            );
                        }
                    }
                    ContainerFormat::MpegTs | ContainerFormat::M2ts => {
                        required_tools.insert(ToolKind::TsMuxer);
                    }
                    other => {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Error,
                            "UNSUPPORTED_MUX_CONTAINER",
                            format!("Target container `{other:?}` is not supported in Mux mode."),
                            Some("Use Matroska (.mkv), WebM (.webm), Mp4 (.mp4), Mov (.mov), MpegTs (.ts), or M2ts (.m2ts)."),
                        );
                    }
                }
                if let Some(chap_idx) = external_chapters_input {
                    if *chap_idx >= graphs.len() {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Error,
                            "INVALID_CHAPTERS_INPUT",
                            format!("External chapters input index ({chap_idx}) is out of bounds for `inputs`."),
                            None,
                        );
                    }
                }
            }
            JobOutputMode::Bluray { .. } => {
                required_tools.insert(ToolKind::TsMuxer);
            }
            JobOutputMode::Demux {
                extract_chapters,
                extract_attachments,
                extract_rpu,
                extract_hdr10_plus,
                sidecars,
                ..
            } => {
                if let Some(g0) = graphs.first() {
                    if matches!(g0.container, ContainerFormat::Matroska | ContainerFormat::WebM)
                        && ((*extract_chapters && !has_explicit_chapter_op && !g0.chapters.is_empty())
                            || (*extract_attachments
                                && !has_explicit_attachment_op
                                && g0.attachments_count > 0))
                    {
                        required_tools.insert(ToolKind::MkvExtract);
                        has_effective_demux_extras = true;
                    }

                    for (sc_idx, sc) in sidecars.iter().enumerate() {
                        if sc.source_input_index >= graphs.len() {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Error,
                                "INVALID_SIDECAR_INPUT_INDEX",
                                format!(
                                    "sidecars[{sc_idx}]: invalid `source_input_index` {} (total inputs: {}).",
                                    sc.source_input_index,
                                    graphs.len()
                                ),
                                None,
                            );
                            continue;
                        }
                        let sc_graph = &graphs[sc.source_input_index];
                        let Some(sc_track) = sc_graph
                            .tracks
                            .iter()
                            .find(|t| t.index == sc.source_track_index)
                        else {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Error,
                                "INVALID_SIDECAR_TRACK_INDEX",
                                format!(
                                    "sidecars[{sc_idx}]: track #{} does not exist in input #{} ({}).",
                                    sc.source_track_index,
                                    sc.source_input_index,
                                    sc_graph.path.display()
                                ),
                                None,
                            );
                            continue;
                        };
                        let codec_low = format!("{} {}", sc_track.codec_id, sc_track.codec_name)
                            .to_ascii_lowercase();
                        let is_hevc = sc_track.kind == TrackKind::Video
                            && (codec_low.contains("hevc")
                                || codec_low.contains("h265")
                                || codec_low.contains("h.265"));
                        if !is_hevc {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Error,
                                "SIDECAR_REQUIRES_HEVC",
                                format!(
                                    "sidecars[{sc_idx}]: DV/HDR10+ sidecar extraction requires an HEVC video track (got {:?} '{}').",
                                    sc_track.kind, sc_track.codec_name
                                ),
                                None,
                            );
                            continue;
                        }

                        has_effective_demux_extras = true;
                        let parent_video_copied = spec.track_ops.iter().any(|op| {
                            op.source_input_index == sc.source_input_index
                                && op.source_track_index == sc.source_track_index
                                && !matches!(op.action, TrackAction::Drop)
                        });
                        if sc_graph.container.is_container() {
                            if enable_streaming_pipe
                                && !parent_video_copied
                                && tool_paths.contains_key(&ToolKind::Ffmpeg)
                            {
                                required_tools.insert(ToolKind::Ffmpeg);
                            } else {
                                add_demux_tool(sc_graph, sc_track, &mut required_tools);
                            }
                        }

                        let (dv_opt, has_h10p) = match &sc_track.details {
                            TrackDetails::Video(v) => {
                                (v.hdr.dolby_vision.as_ref(), v.hdr.has_hdr10_plus)
                            }
                            _ => (None, false),
                        };

                        match &sc.kind {
                            DemuxSidecarKind::DolbyVisionRpu { .. } => {
                                required_tools.insert(ToolKind::DoviTool);
                                if dv_opt.is_none() {
                                    push_issue(
                                        &mut issues,
                                        IssueSeverity::Warning,
                                        "DEMUX_NO_DV_DETECTED",
                                        format!(
                                            "No Dolby Vision metadata detected on track #{} (input #{}): RPU extraction may fail.",
                                            sc.source_track_index, sc.source_input_index
                                        ),
                                        None,
                                    );
                                }
                            }
                            DemuxSidecarKind::DolbyVisionBaseLayer => {
                                required_tools.insert(ToolKind::DoviTool);
                                if dv_opt.is_none() {
                                    push_issue(
                                        &mut issues,
                                        IssueSeverity::Warning,
                                        "DEMUX_NO_DV_DETECTED",
                                        format!(
                                            "No Dolby Vision metadata detected on track #{} (input #{}): Base Layer extraction may simply strip nothing.",
                                            sc.source_track_index, sc.source_input_index
                                        ),
                                        None,
                                    );
                                }
                            }
                            DemuxSidecarKind::DolbyVisionEnhancementLayer => {
                                required_tools.insert(ToolKind::DoviTool);
                                if dv_opt.map(|d| d.profile) != Some(DolbyVisionProfile::Profile7) {
                                    push_issue(
                                        &mut issues,
                                        IssueSeverity::Warning,
                                        "DEMUX_EL_REQUIRES_PROFILE7",
                                        format!(
                                            "Enhancement Layer (EL.hevc) extraction requested on track #{} (input #{}), which is not Dolby Vision Profile 7.",
                                            sc.source_track_index, sc.source_input_index
                                        ),
                                        None,
                                    );
                                }
                            }
                            DemuxSidecarKind::Hdr10PlusJson => {
                                required_tools.insert(ToolKind::Hdr10PlusTool);
                                if !has_h10p {
                                    push_issue(
                                        &mut issues,
                                        IssueSeverity::Warning,
                                        "DEMUX_NO_HDR10PLUS_DETECTED",
                                        format!(
                                            "No HDR10+ dynamic metadata detected on track #{} (input #{}): JSON extraction may fail.",
                                            sc.source_track_index, sc.source_input_index
                                        ),
                                        None,
                                    );
                                }
                            }
                        }
                    }

                    if *extract_rpu || *extract_hdr10_plus {
                        let has_any_active_track_op = spec
                            .track_ops
                            .iter()
                            .any(|op| !matches!(op.action, TrackAction::Drop));
                        let g0_video_selected = g0
                            .tracks
                            .iter()
                            .find(|t| t.kind == TrackKind::Video)
                            .is_some_and(|vid| {
                                spec.track_ops.iter().any(|op| {
                                    op.source_input_index == 0
                                        && op.source_track_index == vid.index
                                        && !matches!(op.action, TrackAction::Drop)
                                })
                            });
                        let allow_hdr_sidecars = !has_any_active_track_op || g0_video_selected;
                        if allow_hdr_sidecars {
                        match g0.tracks.iter().find(|t| t.kind == TrackKind::Video) {
                            None => {
                                push_issue(
                                    &mut issues,
                                    IssueSeverity::Info,
                                    "DEMUX_NO_VIDEO_FOR_HDR_SIDECAR",
                                    "No video track present in the source: Dolby Vision RPU / HDR10+ sidecar extraction will be skipped.",
                                    None,
                                );
                            }
                            Some(vid) => {
                                let codec_low = format!("{} {}", vid.codec_id, vid.codec_name)
                                    .to_ascii_lowercase();
                                let is_hevc = codec_low.contains("hevc")
                                    || codec_low.contains("h265")
                                    || codec_low.contains("h.265");
                                if !is_hevc {
                                    push_issue(
                                        &mut issues,
                                        IssueSeverity::Info,
                                        "DEMUX_HDR_SIDECAR_NON_HEVC",
                                        format!(
                                            "Video track #{} ({}) is not HEVC: Dolby Vision RPU / HDR10+ sidecar extraction will be skipped.",
                                            vid.index, vid.codec_name
                                        ),
                                        None,
                                    );
                                } else {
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

                                    let mut will_rpu = false;
                                    if *extract_rpu {
                                        if detected_dv {
                                            required_tools.insert(ToolKind::DoviTool);
                                            will_rpu = true;
                                        } else if mediainfo_degraded
                                            && tool_paths.contains_key(&ToolKind::DoviTool)
                                        {
                                            will_rpu = true;
                                        } else {
                                            push_issue(
                                                &mut issues,
                                                IssueSeverity::Info,
                                                "DEMUX_NO_DV_DETECTED",
                                                "No Dolby Vision metadata detected in the source: the RPU sidecar (.bin) will be skipped during demux.",
                                                None,
                                            );
                                        }
                                    }

                                    let mut will_hdr10plus = false;
                                    if *extract_hdr10_plus {
                                        if detected_hdr10_plus {
                                            required_tools.insert(ToolKind::Hdr10PlusTool);
                                            will_hdr10plus = true;
                                        } else if mediainfo_degraded
                                            && tool_paths.contains_key(&ToolKind::Hdr10PlusTool)
                                        {
                                            will_hdr10plus = true;
                                        } else {
                                            push_issue(
                                                &mut issues,
                                                IssueSeverity::Info,
                                                "DEMUX_NO_HDR10PLUS_DETECTED",
                                                "No HDR10+ dynamic metadata detected in the source: the HDR10+ sidecar (.json) will be skipped during demux.",
                                                None,
                                            );
                                        }
                                    }

                                    if will_rpu || will_hdr10plus {
                                        has_effective_demux_extras = true;
                                        if g0.container.is_container() {
                                            let video_copied_in_demux = spec.track_ops.iter().any(|op| {
                                                op.source_input_index == 0
                                                    && op.source_track_index == vid.index
                                                    && !matches!(op.action, TrackAction::Drop)
                                            });
                                            if enable_streaming_pipe
                                                && !video_copied_in_demux
                                                && tool_paths.contains_key(&ToolKind::Ffmpeg)
                                            {
                                                required_tools.insert(ToolKind::Ffmpeg);
                                            } else {
                                                add_demux_tool(g0, vid, &mut required_tools);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        }
                    }
                }
            }
            JobOutputMode::PatchMkvInPlace { target_path, .. } => {
                required_tools.insert(ToolKind::MkvPropEdit);
                let is_mkv = target_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        matches!(ext.to_ascii_lowercase().as_str(), "mkv" | "mka" | "mks" | "webm")
                    });
                if !is_mkv {
                    push_issue(
                        &mut issues,
                        IssueSeverity::Error,
                        "PATCH_UNSUPPORTED_CONTAINER",
                        "In-place header patching is only supported for Matroska (.mkv/.mka/.mks) and WebM (.webm) files.",
                        None,
                    );
                }
            }
        }

        let mut active_ops = 0usize;
        let mut video_stages_multiplier = 0u64;
        let mut audio_transcode_count = 0u64;
        let mut seen_tracks: HashSet<(usize, u32)> = HashSet::new();
        let mut recalibrated_inputs: HashMap<usize, (Rational, Rational, f64)> = HashMap::new();

        for (op_idx, op) in spec.track_ops.iter().enumerate() {
            if op.source_input_index >= graphs.len() {
                push_issue(
                    &mut issues,
                    IssueSeverity::Error,
                    "INVALID_INPUT_INDEX",
                    format!(
                        "track_ops[{op_idx}]: invalid `source_input_index` {} (total inputs: {}).",
                        op.source_input_index,
                        graphs.len()
                    ),
                    None,
                );
                continue;
            }

            let graph = &graphs[op.source_input_index];
            let Some(track) = graph
                .tracks
                .iter()
                .find(|t| t.index == op.source_track_index)
            else {
                push_issue(
                    &mut issues,
                    IssueSeverity::Error,
                    "INVALID_TRACK_INDEX",
                    format!(
                        "track_ops[{op_idx}]: track #{} does not exist in input #{} ({}).",
                        op.source_track_index,
                        op.source_input_index,
                        graph.path.display()
                    ),
                    None,
                );
                continue;
            };

            if matches!(op.action, TrackAction::Drop) {
                continue;
            }

            if !seen_tracks.insert((op.source_input_index, op.source_track_index)) {
                push_issue(
                    &mut issues,
                    IssueSeverity::Warning,
                    "DUPLICATE_TRACK_OP",
                    format!(
                        "Track #{} from input #{} appears multiple times in `track_ops`.",
                        op.source_track_index, op.source_input_index
                    ),
                    Some("Remove accidental duplicates unless you intend to export multiple versions of the same track."),
                );
            }

            active_ops += 1;

            // Validate compatibility between TrackKind and TrackAction + collect required tools
            match &op.action {
                TrackAction::Copy => {
                    if track.kind == TrackKind::Chapters {
                        if matches!(spec.output, JobOutputMode::Demux { .. }) {
                            if matches!(
                                graph.container,
                                ContainerFormat::Matroska | ContainerFormat::WebM
                            ) {
                                required_tools.insert(ToolKind::MkvExtract);
                            } else if graph.container.is_container() {
                                required_tools.insert(ToolKind::Ffmpeg);
                            }
                        }
                    } else if track.kind == TrackKind::Attachment {
                        let is_cover_art = matches!(
                            &track.details,
                            TrackDetails::Attachment(a) if a.is_cover_art
                        );
                        match &spec.output {
                            JobOutputMode::Demux { .. } => {
                                if matches!(
                                    graph.container,
                                    ContainerFormat::Matroska | ContainerFormat::WebM
                                ) {
                                    required_tools.insert(ToolKind::MkvExtract);
                                } else if graph.container.is_container() {
                                    required_tools.insert(ToolKind::Ffmpeg);
                                }
                            }
                            JobOutputMode::Mux {
                                target_container: ContainerFormat::Matroska | ContainerFormat::WebM,
                                ..
                            } => {
                                if !matches!(
                                    graph.container,
                                    ContainerFormat::Matroska | ContainerFormat::WebM
                                ) && track.ffprobe_stream_index.is_some()
                                {
                                    required_tools.insert(ToolKind::Ffmpeg);
                                }
                            }
                            JobOutputMode::Mux {
                                target_container: ContainerFormat::Mp4 | ContainerFormat::Mov,
                                ..
                            } => {
                                if !is_cover_art {
                                    push_issue(
                                        &mut issues,
                                        IssueSeverity::Info,
                                        "MP4_ATTACHMENT_UNSUPPORTED",
                                        format!(
                                            "Attachment #{} ({}) is not cover art and will be skipped for MP4/MOV output.",
                                            track.index,
                                            track.title.as_deref().unwrap_or(&track.codec_name)
                                        ),
                                        Some("Use Matroska (.mkv) to embed non-image attachments such as fonts."),
                                    );
                                } else if matches!(
                                    graph.container,
                                    ContainerFormat::Matroska | ContainerFormat::WebM
                                ) {
                                    required_tools.insert(ToolKind::MkvExtract);
                                } else if mp4_uses_mp4box && track.ffprobe_stream_index.is_some() {
                                    required_tools.insert(ToolKind::Ffmpeg);
                                }
                            }
                            JobOutputMode::Mux {
                                target_container: ContainerFormat::MpegTs | ContainerFormat::M2ts,
                                ..
                            }
                            | JobOutputMode::Bluray { .. } => {
                                push_issue(
                                    &mut issues,
                                    IssueSeverity::Info,
                                    "TS_ATTACHMENT_UNSUPPORTED",
                                    format!(
                                        "Attachment #{} ({}) cannot be embedded in MPEG-TS/M2TS/Blu-ray; it will be skipped.",
                                        track.index,
                                        track.title.as_deref().unwrap_or(&track.codec_name)
                                    ),
                                    Some("Use Matroska (.mkv) or MP4 (.mp4) to preserve cover art."),
                                );
                            }
                            _ => {}
                        }
                    } else if matches!(spec.output, JobOutputMode::Demux { .. })
                        && graph.container.is_container()
                    {
                        add_demux_tool(graph, track, &mut required_tools);
                    } else if mp4_uses_mp4box && graph.container.is_container() {
                        add_demux_tool(graph, track, &mut required_tools);
                    } else if matches!(
                        spec.output,
                        JobOutputMode::Mux {
                            target_container: ContainerFormat::Matroska | ContainerFormat::WebM,
                            ..
                        }
                    ) && graph.container.is_container()
                        && track.container_track_id.is_none()
                    {
                        add_demux_tool(graph, track, &mut required_tools);
                    }
                    validate_copy_compatibility(
                        &spec.output,
                        graph,
                        track,
                        op.frame_rate_override.is_some(),
                        &mut issues,
                    );
                }
                TrackAction::Drop => unreachable!(),
                TrackAction::ProcessHdr(hdr_op) => {
                    if track.kind != TrackKind::Video {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Error,
                            "ACTION_TRACK_MISMATCH",
                            format!(
                                "track_ops[{op_idx}]: `ProcessHdr` only applies to Video tracks (found {:?}).",
                                track.kind
                            ),
                            None,
                        );
                        continue;
                    }
                    let is_advanced_noop = matches!(
                        hdr_op,
                        HdrProcessingOp::Advanced {
                            dolby_vision: DvProcessingMode::Keep,
                            hdr10_plus: Hdr10PlusProcessingMode::Keep,
                        }
                    );
                    if is_advanced_noop {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Warning,
                            "ADVANCED_HDR_NOOP",
                            format!(
                                "track_ops[{op_idx}]: Advanced DV & HDR is set to Keep for both Dolby Vision and HDR10+; track will be copied unchanged."
                            ),
                            Some("Change Dolby Vision or HDR10+ operation, or set track action to Copy."),
                        );
                        continue;
                    }
                    let uses_streaming_pipe = enable_streaming_pipe
                        && graph.container.is_container()
                        && match hdr_op {
                            HdrProcessingOp::ConvertDv7To81 {
                                explicit_crop: None,
                                ..
                            }
                            | HdrProcessingOp::BakeDv7FelTo81 { .. }
                            | HdrProcessingOp::StripDolbyVisionToHdr10
                            | HdrProcessingOp::StripHdr10Plus
                            | HdrProcessingOp::ExtractRpuOnly { .. } => true,
                            HdrProcessingOp::Advanced {
                                dolby_vision,
                                hdr10_plus,
                            } => {
                                matches!(
                                    hdr10_plus,
                                    Hdr10PlusProcessingMode::Keep | Hdr10PlusProcessingMode::Strip
                                ) && matches!(
                                    (dolby_vision, hdr10_plus),
                                    (DvProcessingMode::Keep, Hdr10PlusProcessingMode::Strip)
                                        | (DvProcessingMode::Strip, _)
                                        | (
                                            DvProcessingMode::ConvertProfile {
                                                explicit_crop: None,
                                                ..
                                            },
                                            _
                                        )
                                        | (DvProcessingMode::BakeDv7FelTo81 { .. }, _)
                                )
                            }
                            _ => false,
                        };
                    if uses_streaming_pipe {
                        required_tools.insert(ToolKind::Ffmpeg);
                    } else if graph.container.is_container() {
                        add_demux_tool(graph, track, &mut required_tools);
                        video_stages_multiplier += 1;
                    }
                    validate_hdr_op(
                        hdr_op,
                        graphs,
                        track,
                        hardware,
                        &mut required_tools,
                        &mut video_stages_multiplier,
                        &mut issues,
                    );
                }
                TrackAction::TranscodeVideo(vspec) => {
                    if track.kind != TrackKind::Video {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Error,
                            "ACTION_TRACK_MISMATCH",
                            format!(
                                "track_ops[{op_idx}]: `TranscodeVideo` only applies to Video tracks (found {:?}).",
                                track.kind
                            ),
                            None,
                        );
                        continue;
                    }
                    video_stages_multiplier += 1;
                    if vspec.backend == VideoEncoderBackend::FfmpegCpu
                        && vspec.codec == TargetVideoCodec::Hevc
                        && vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr
                        && matches!(
                            &track.details,
                            TrackDetails::Video(v) if v.hdr.dolby_vision.is_some() || v.hdr.has_hdr10_plus
                        )
                    {
                        video_stages_multiplier += 1;
                    }
                    validate_video_transcode(
                        vspec,
                        track,
                        hardware,
                        &mut required_tools,
                        &mut issues,
                    );
                    if vspec.fps_mode == VideoFpsChangeMode::ChangeDuration {
                        if let Some(target_fps) = vspec.target_fps {
                            let src_fps = match &track.details {
                                TrackDetails::Video(v) => v
                                    .frame_rate
                                    .filter(|r| crate::inspector::is_sane_video_fps(*r)),
                                _ => None,
                            }
                            .or(op.frame_rate_override);
                            if let (Some(sf), Some(tf_val)) = (
                                src_fps.and_then(rational_fps_f64),
                                rational_fps_f64(target_fps),
                            ) {
                                let factor = tf_val / sf;
                                if (factor - 1.0).abs() > 1e-6
                                    && (0.05..=20.0).contains(&factor)
                                {
                                    recalibrated_inputs.insert(
                                        op.source_input_index,
                                        (src_fps.unwrap(), target_fps, factor),
                                    );
                                }
                            }
                        }
                    }
                }
                TrackAction::TranscodeAudio(aspec) => {
                    if track.kind != TrackKind::Audio {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Error,
                            "ACTION_TRACK_MISMATCH",
                            format!(
                                "track_ops[{op_idx}]: `TranscodeAudio` only applies to Audio tracks (found {:?}).",
                                track.kind
                            ),
                            None,
                        );
                        continue;
                    }
                    audio_transcode_count += 1;
                    required_tools.insert(ToolKind::Ffmpeg);
                    validate_audio_transcode(&spec.output, aspec, &mut issues);
                }
                TrackAction::ExtractAudioCore => {
                    if track.kind != TrackKind::Audio {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Error,
                            "ACTION_TRACK_MISMATCH",
                            format!(
                                "track_ops[{op_idx}]: `ExtractAudioCore` only applies to Audio tracks (found {:?}).",
                                track.kind
                            ),
                            None,
                        );
                        continue;
                    }
                    required_tools.insert(ToolKind::Ffmpeg);
                    audio_transcode_count += 1;
                    validate_extract_audio_core(track, &mut issues);
                }
                TrackAction::OcrSubtitle(ocr) => {
                    if track.kind != TrackKind::Subtitle {
                        push_issue(
                            &mut issues,
                            IssueSeverity::Error,
                            "ACTION_TRACK_MISMATCH",
                            format!(
                                "track_ops[{op_idx}]: `OcrSubtitle` only applies to Subtitle tracks (found {:?}).",
                                track.kind
                            ),
                            None,
                        );
                        continue;
                    }
                    if graph.container.is_container() {
                        add_demux_tool(graph, track, &mut required_tools);
                    }
                    required_tools.insert(ToolKind::SubtitleEdit);
                    let target_is_graphical = ocr.target_format.is_graphical();
                    match &spec.output {
                        JobOutputMode::Mux {
                            target_container: ContainerFormat::Mp4 | ContainerFormat::Mov,
                            ..
                        } if target_is_graphical => {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Error,
                                "MP4_GRAPHICAL_SUB_INCOMPATIBLE",
                                format!(
                                    "Target subtitle format {:?} is not supported in MP4/MOV containers.",
                                    ocr.target_format
                                ),
                                Some("Choose SRT, ASS, or WebVTT, or switch the output container to Matroska (.mkv)."),
                            );
                        }
                        JobOutputMode::Mux {
                            target_container: ContainerFormat::WebM,
                            ..
                        } if ocr.target_format != TargetSubtitleFormat::WebVtt => {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Error,
                                "WEBM_SUBTITLE_INCOMPATIBLE",
                                format!(
                                    "Target subtitle format {:?} is not supported in WebM (WebVTT only).",
                                    ocr.target_format
                                ),
                                Some("Choose WebVTT (.vtt) or switch the output container to Matroska (.mkv)."),
                            );
                        }
                        JobOutputMode::Mux {
                            target_container: ContainerFormat::MpegTs | ContainerFormat::M2ts,
                            ..
                        }
                        | JobOutputMode::Bluray { .. }
                            if ocr.target_format == TargetSubtitleFormat::VobSub =>
                        {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Error,
                                "TS_VOBSUB_INCOMPATIBLE",
                                "DVD VobSub (.sub/.idx) is not supported in MPEG-TS/M2TS/Blu-ray output.".to_string(),
                                Some("Choose Blu-ray PGS (.sup) or switch the output container to Matroska (.mkv)."),
                            );
                        }
                        _ => {}
                    }
                    if let TrackDetails::Subtitle(s) = &track.details {
                        if !s.is_graphical && !target_is_graphical {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Info,
                                "SUBTITLE_ALREADY_TEXT",
                                format!(
                                    "Subtitle track #{} is text-based ({:?}); seconv will convert it directly to {:?} without OCR.",
                                    track.index, s.format, ocr.target_format
                                ),
                                None,
                            );
                        } else if s.is_graphical && target_is_graphical {
                            push_issue(
                                &mut issues,
                                IssueSeverity::Info,
                                "SUBTITLE_IMAGE_TO_IMAGE",
                                format!(
                                    "Subtitle track #{} ({:?}) will be converted directly to {:?} (bitmap-to-bitmap, no OCR required).",
                                    track.index, s.format, ocr.target_format
                                ),
                                None,
                            );
                        } else if s.is_graphical && !target_is_graphical {
                            match ocr.engine {
                                OcrEngineKind::Tesseract => {
                                    required_tools.insert(ToolKind::Tesseract);
                                    if crate::toolchain::resolve_ocr_python_and_script(tool_paths)
                                        .is_none()
                                    {
                                        push_issue(
                                            &mut issues,
                                            IssueSeverity::Error,
                                            "OCR_RUNNER_MISSING",
                                            format!(
                                                "Subtitle track #{}: local OCR runner (`tools/vs/python.exe` + `tools/ocr/nexmux_ocr.py`) was not found.",
                                                track.index
                                            ),
                                            Some("Run `scripts/fetch-tools.ps1` or reinstall NexusMuxer."),
                                        );
                                    }
                                }
                                OcrEngineKind::PaddleOcr => {
                                    let runner_ok =
                                        crate::toolchain::resolve_ocr_python_and_script(tool_paths)
                                            .is_some();
                                    let det_ok =
                                        crate::toolchain::resolve_paddle_models_dir(tool_paths)
                                            .is_some_and(|d| {
                                                d.join("ch_PP-OCRv5_det_mobile.onnx").is_file()
                                            });
                                    if !runner_ok || !det_ok {
                                        push_issue(
                                            &mut issues,
                                            IssueSeverity::Error,
                                            "OCR_PADDLE_MISSING",
                                            format!(
                                                "Subtitle track #{}: bundled PaddleOCR PP-OCRv5 ONNX runtime/models were not found in `tools/ocr/`.",
                                                track.index
                                            ),
                                            Some("Run `scripts/fetch-tools.ps1` or switch OCR engine to Tesseract 5."),
                                        );
                                    }
                                }
                                OcrEngineKind::VisionLlm => {
                                    if crate::toolchain::resolve_ocr_python_and_script(tool_paths)
                                        .is_none()
                                    {
                                        push_issue(
                                            &mut issues,
                                            IssueSeverity::Error,
                                            "OCR_RUNNER_MISSING",
                                            format!(
                                                "Subtitle track #{}: local OCR runner (`tools/vs/python.exe` + `tools/ocr/nexmux_ocr.py`) was not found.",
                                                track.index
                                            ),
                                            Some("Run `scripts/fetch-tools.ps1` or reinstall NexusMuxer."),
                                        );
                                    } else if !crate::toolchain::is_vision_llm_addon_installed() {
                                        push_issue(
                                            &mut issues,
                                            IssueSeverity::Error,
                                            "OCR_VISION_LLM_NOT_INSTALLED",
                                            format!(
                                                "Subtitle track #{}: optional local Vision-LLM OCR add-on (GLM-OCR 0.9B Q8_0) is not installed.",
                                                track.index
                                            ),
                                            Some("Install the Vision-LLM add-on from Track Properties or Settings, or choose PaddleOCR / Tesseract 5."),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Ensure at least one active operation is present
        if active_ops == 0 && !has_effective_demux_extras {
            push_issue(
                &mut issues,
                IssueSeverity::Error,
                "NO_ACTIVE_TRACKS",
                "No active tracks selected in the job (all tracks are Drop or `track_ops` is empty).",
                Some("Select at least one track to copy, process, or extract."),
            );
        }

        // Pre-flight checks for companion tracks recalibrated by GPU FPS speed changes.
        let is_mkv_output = matches!(
            spec.output,
            JobOutputMode::Mux {
                target_container: ContainerFormat::Matroska | ContainerFormat::WebM,
                ..
            }
        );
        let mut recal_input_ids: Vec<usize> = recalibrated_inputs.keys().copied().collect();
        recal_input_ids.sort_unstable();
        for input_idx in recal_input_ids {
            let (src_fps, dst_fps, factor) = recalibrated_inputs[&input_idx];
            let mut audio_count = 0usize;
            let mut sub_count = 0usize;
            let mut needs_ffmpeg_audio = false;
            let mut needs_seconv_sub = false;
            let mut has_graphical_sub_non_mkv = false;

            for op in &spec.track_ops {
                if op.source_input_index != input_idx || matches!(op.action, TrackAction::Drop) {
                    continue;
                }
                let Some(track) = graphs
                    .get(op.source_input_index)
                    .and_then(|g| g.tracks.iter().find(|t| t.index == op.source_track_index))
                else {
                    continue;
                };
                match track.kind {
                    TrackKind::Audio => {
                        audio_count += 1;
                        if matches!(op.action, TrackAction::Copy | TrackAction::ExtractAudioCore) {
                            needs_ffmpeg_audio = true;
                            audio_transcode_count += 1;
                        }
                    }
                    TrackKind::Subtitle => {
                        sub_count += 1;
                        if !is_mkv_output && matches!(op.action, TrackAction::Copy) {
                            let is_graphical = matches!(
                                &track.details,
                                TrackDetails::Subtitle(s) if s.is_graphical
                            );
                            if is_graphical {
                                has_graphical_sub_non_mkv = true;
                            } else {
                                needs_seconv_sub = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            if needs_ffmpeg_audio {
                required_tools.insert(ToolKind::Ffmpeg);
            }
            if needs_seconv_sub {
                required_tools.insert(ToolKind::SubtitleEdit);
            }
            if has_graphical_sub_non_mkv {
                push_issue(
                    &mut issues,
                    IssueSeverity::Warning,
                    "VIDEO_FPS_GRAPHICAL_SUB_NON_MKV",
                    format!(
                        "Input #{input_idx} contains graphical subtitles (PGS/VobSub) that cannot be retimed losslessly outside Matroska/WebM."
                    ),
                    Some("Output to Matroska (.mkv) for lossless timestamp stretching, or enable OCR to a text format (SRT/ASS/WebVTT)."),
                );
            }

            let src_val = rational_fps_f64(src_fps).unwrap_or(0.0);
            let dst_val = rational_fps_f64(dst_fps).unwrap_or(0.0);
            push_issue(
                &mut issues,
                IssueSeverity::Info,
                "VIDEO_FPS_DURATION_RECALIBRATION",
                format!(
                    "Video FPS speed change ({src_val:.3} -> {dst_val:.3} fps, {factor:.3}x): {audio_count} audio track(s) and {sub_count} subtitle track(s) from input #{input_idx} will be automatically recalibrated."
                ),
                None,
            );
        }

        // Verify required external binaries exist in the toolchain
        let mut sorted_tools: Vec<ToolKind> = required_tools.into_iter().collect();
        sorted_tools.sort_by_key(|t| t.windows_filename());
        for tool in sorted_tools {
            if !tool_paths.contains_key(&tool) {
                push_issue(
                    &mut issues,
                    IssueSeverity::Error,
                    "MISSING_TOOL",
                    format!(
                        "Required tool not found in toolchain: {} ({tool:?}).",
                        tool.windows_filename()
                    ),
                    Some("Verify the toolchain with `nexmux doctor` or reinstall NexusMuxer."),
                );
            }
        }

        // Estimate output size and peak scratch usage
        let total_input_bytes: u64 = graphs.iter().map(|g| g.file_size_bytes).sum();
        let estimated_output_bytes = estimate_output_bytes(spec, total_input_bytes, audio_transcode_count);
        let estimated_peak_scratch_bytes = estimate_peak_scratch_bytes(
            spec,
            total_input_bytes,
            video_stages_multiplier,
            audio_transcode_count,
            mp4_uses_mp4box,
        );

        // Verify available free disk space on scratch and output volumes
        let scratch_root_buf = resolve_effective_scratch_root(spec, default_scratch_root);
        let scratch_root = scratch_root_buf.as_path();
        if let Ok(free_scratch) = free_disk_space_bytes(scratch_root) {
            let needed = estimated_peak_scratch_bytes.saturating_add(DISK_SAFETY_MARGIN_BYTES);
            if free_scratch < needed {
                push_issue(
                    &mut issues,
                    IssueSeverity::Error,
                    "INSUFFICIENT_SCRATCH_SPACE",
                    format!(
                        "Insufficient free space on scratch volume ({}): {:.2} GiB available, {:.2} GiB estimated needed.",
                        scratch_root.display(),
                        bytes_to_gib(free_scratch),
                        bytes_to_gib(needed)
                    ),
                    Some("Move `scratch_dir` to an NVMe/HDD volume with more free space."),
                );
            }
        }

        let output_target_path = match &spec.output {
            JobOutputMode::Mux { output_path, .. } => output_path.as_path(),
            JobOutputMode::Bluray { output_path, .. } => output_path.as_path(),
            JobOutputMode::Demux { output_dir, .. } => output_dir.as_path(),
            JobOutputMode::PatchMkvInPlace { target_path, .. } => target_path.as_path(),
        };

        if let Ok(free_out) = free_disk_space_bytes(output_target_path) {
            let needed = estimated_output_bytes.saturating_add(DISK_SAFETY_MARGIN_BYTES);
            if free_out < needed {
                push_issue(
                    &mut issues,
                    IssueSeverity::Error,
                    "INSUFFICIENT_OUTPUT_SPACE",
                    format!(
                        "Insufficient free space on output volume ({}): {:.2} GiB available, {:.2} GiB estimated needed.",
                        output_target_path.display(),
                        bytes_to_gib(free_out),
                        bytes_to_gib(needed)
                    ),
                    Some("Free up disk space or choose a different destination drive."),
                );
            }
        }

        // Notify when destination already exists and will be auto-suffixed (_2, _3, ...).
        match &spec.output {
            JobOutputMode::Mux { output_path, .. } if !output_path.as_os_str().is_empty() => {
                let resolved = resolve_unique_file_path(output_path, &HashSet::new());
                if resolved != *output_path {
                    push_issue(
                        &mut issues,
                        IssueSeverity::Info,
                        "OUTPUT_EXISTS_AUTO_RENAME",
                        format!(
                            "Output file '{}' already exists. It will automatically be saved as '{}'.",
                            output_path.display(),
                            resolved.display()
                        ),
                        None,
                    );
                }
            }
            JobOutputMode::Bluray {
                output_path,
                as_iso,
            } if !output_path.as_os_str().is_empty() => {
                let resolved = if *as_iso {
                    resolve_unique_file_path(output_path, &HashSet::new())
                } else {
                    resolve_unique_dir_path(output_path, &HashSet::new())
                };
                if resolved != *output_path {
                    push_issue(
                        &mut issues,
                        IssueSeverity::Info,
                        "OUTPUT_EXISTS_AUTO_RENAME",
                        format!(
                            "Output target '{}' already exists. It will automatically be saved as '{}'.",
                            output_path.display(),
                            resolved.display()
                        ),
                        None,
                    );
                }
            }
            _ => {}
        }

        build_report(issues, estimated_peak_scratch_bytes, estimated_output_bytes)
    }
}

fn add_demux_tool(graph: &MediaGraph, track: &Track, required_tools: &mut HashSet<ToolKind>) {
    if matches!(
        graph.container,
        ContainerFormat::Matroska | ContainerFormat::WebM
    ) && track.container_track_id.is_some()
    {
        required_tools.insert(ToolKind::MkvExtract);
    } else {
        required_tools.insert(ToolKind::Ffmpeg);
    }
}

fn validate_copy_compatibility(
    output: &JobOutputMode,
    graph: &MediaGraph,
    track: &Track,
    has_fps_override: bool,
    issues: &mut Vec<ValidationIssue>,
) {
    let codec_low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();

    match output {
        JobOutputMode::Mux {
            target_container, ..
        } => match target_container {
            ContainerFormat::Mp4 | ContainerFormat::Mov => {
                if track.kind == TrackKind::Audio {
                    if codec_low.contains("dts") {
                        push_issue(
                            issues,
                            IssueSeverity::Error,
                            "MP4_DTS_INCOMPATIBLE",
                            format!(
                                "Audio track #{} ({}) is not compatible with {:?} container.",
                                track.index, track.codec_name, target_container
                            ),
                            Some("Use `TranscodeAudio` to E-AC3 (1536 kbps) or AC3 (640 kbps), or switch the container to Matroska (.mkv)."),
                        );
                    } else if codec_low.contains("truehd") || codec_low.contains("mlp") {
                        push_issue(
                            issues,
                            IssueSeverity::Warning,
                            "MP4_TRUEHD_LIMITED",
                            format!(
                                "Audio track #{} (Dolby TrueHD) in {:?}: supported by recent MP4Box builds, but rejected by many players/Smart TVs.",
                                track.index, target_container
                            ),
                            Some("Consider Matroska (.mkv) for TrueHD, or add/convert an E-AC3 track."),
                        );
                    }
                } else if track.kind == TrackKind::Subtitle {
                    if let TrackDetails::Subtitle(s) = &track.details {
                        if s.is_graphical {
                            push_issue(
                                issues,
                                IssueSeverity::Error,
                                "MP4_GRAPHICAL_SUB_INCOMPATIBLE",
                                format!(
                                    "Graphical subtitle #{} ({:?}) is not supported in {:?}.",
                                    track.index, s.format, target_container
                                ),
                                Some("Use `OcrSubtitle` (SubtitleEdit -> SRT) or set `Drop`."),
                            );
                        }
                    }
                } else if track.kind == TrackKind::Video && graph.container.is_standalone_component()
                {
                    let has_fps = matches!(
                        &track.details,
                        TrackDetails::Video(v) if v.frame_rate.is_some()
                    );
                    if !has_fps && !has_fps_override {
                        push_issue(
                            issues,
                            IssueSeverity::Warning,
                            "RAW_VIDEO_NO_FPS",
                            format!(
                                "Raw video stream #{} has no detected FPS and no `frame_rate_override`.",
                                track.index
                            ),
                            Some("Set `frame_rate_override` (e.g. 24000/1001) to avoid A/V desynchronization in MP4Box."),
                        );
                    }
                }
            }
            ContainerFormat::WebM => {
                if track.kind == TrackKind::Video
                    && !(codec_low.contains("vp8")
                        || codec_low.contains("vp9")
                        || codec_low.contains("av1"))
                {
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "WEBM_VIDEO_INCOMPATIBLE",
                        format!(
                            "Video #{} ({}) is not supported in WebM container (VP8/VP9/AV1 only).",
                            track.index, track.codec_name
                        ),
                        Some("Use `TranscodeVideo` to AV1 or select Matroska (.mkv)."),
                    );
                }
                if track.kind == TrackKind::Audio
                    && !(codec_low.contains("opus") || codec_low.contains("vorbis"))
                {
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "WEBM_AUDIO_INCOMPATIBLE",
                        format!(
                            "Audio #{} ({}) is not supported in WebM (Opus/Vorbis only).",
                            track.index, track.codec_name
                        ),
                        Some("Set `TranscodeAudio` to Opus or use Matroska (.mkv)."),
                    );
                }
            }
            ContainerFormat::Matroska => {
                if let TrackDetails::Video(v) = &track.details {
                    if let Some(dv) = &v.hdr.dolby_vision {
                        if dv.profile == DolbyVisionProfile::Profile7 {
                            push_issue(
                                issues,
                                IssueSeverity::Info,
                                "MKV_DV_PROFILE7_HINT",
                                format!(
                                    "Video track #{} is DV Profile 7 in direct copy to MKV: many Smart TVs fall back to HDR10.",
                                    track.index
                                ),
                                Some("Use `ProcessHdr(ConvertDv7To81)` to maximize DV compatibility in MKV."),
                            );
                        }
                    }
                }
            }
            ContainerFormat::MpegTs | ContainerFormat::M2ts => {
                if track.kind == TrackKind::Chapters {
                    push_issue(
                        issues,
                        IssueSeverity::Info,
                        "TS_CHAPTERS_UNSUPPORTED",
                        format!(
                            "Chapter track #{} cannot be embedded inside {:?}; it will be skipped.",
                            track.index, target_container
                        ),
                        Some("Use Matroska (.mkv) or MP4 (.mp4) to preserve chapters."),
                    );
                }
                if track.kind == TrackKind::Audio
                    && (codec_low.contains("flac")
                        || codec_low.contains("opus")
                        || codec_low.contains("alac"))
                {
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "TS_AUDIO_INCOMPATIBLE",
                        format!(
                            "Audio #{} ({}) is not supported by tsMuxeR in {:?}.",
                            track.index, track.codec_name, target_container
                        ),
                        Some("Convert to AC3, E-AC3, or PCM (WAV) with `TranscodeAudio`."),
                    );
                }
            }
            _ => {}
        },
        JobOutputMode::Bluray { .. } => {
            if track.kind == TrackKind::Audio
                && (codec_low.contains("flac")
                    || codec_low.contains("opus")
                    || codec_low.contains("aac"))
            {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "BLURAY_AUDIO_NON_STANDARD",
                    format!(
                        "Audio #{} ({}) is not a standard Blu-ray audio codec (AC3/E-AC3/TrueHD/DTS/LPCM).",
                        track.index, track.codec_name
                    ),
                    Some("Convert to AC3, E-AC3, or 24-bit LPCM for full Blu-ray compliance."),
                );
            }
        }
        JobOutputMode::Demux { .. } | JobOutputMode::PatchMkvInPlace { .. } => {}
    }
}

fn validate_hdr_op(
    hdr_op: &HdrProcessingOp,
    graphs: &[MediaGraph],
    track: &Track,
    hardware: &HardwareCapabilities,
    required_tools: &mut HashSet<ToolKind>,
    video_stages_multiplier: &mut u64,
    issues: &mut Vec<ValidationIssue>,
) {
    let codec_low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    if !(codec_low.contains("hevc") || codec_low.contains("h265") || codec_low.contains("h.265")) {
        push_issue(
            issues,
            IssueSeverity::Error,
            "HDR_OP_REQUIRES_HEVC",
            format!(
                "DV/HDR10+ metadata processing requested on a non-HEVC video track ({}).",
                track.codec_name
            ),
            None,
        );
        return;
    }

    match hdr_op {
        HdrProcessingOp::ConvertDv7To81 { explicit_crop, .. } => {
            required_tools.insert(ToolKind::DoviTool);
            *video_stages_multiplier += if explicit_crop.is_some_and(|c| !c.is_zero()) {
                2
            } else {
                1
            };
            if let TrackDetails::Video(v) = &track.details {
                if v.hdr.dolby_vision.is_none() {
                    push_issue(
                        issues,
                        IssueSeverity::Warning,
                        "NO_DV_DETECTED",
                        "DV7 -> 8.1 conversion requested, but MediaInfo/ffprobe did not detect Dolby Vision on this track.",
                        None,
                    );
                } else if let Some(dv) = &v.hdr.dolby_vision {
                    if dv.profile == DolbyVisionProfile::Profile7
                        && dv.enhancement_layer == Some(nexusmuxer_protocol::EnhancementLayerType::Fel)
                    {
                        push_issue(
                            issues,
                            IssueSeverity::Warning,
                            "DV7_FEL_DISCARD_WARNING",
                            "This track is Dolby Vision Profile 7 FEL. Simple DV7 -> 8.1 conversion discards the Enhancement Layer, which can clip brightness/highlights on complex FEL titles.",
                            Some("Run 'Inspect Complex FEL' or switch to 'Bake DV7 FEL -> 8.1' to preserve the Enhancement Layer."),
                        );
                    }
                }
            }
        }
        HdrProcessingOp::BakeDv7FelTo81 {
            backend,
            quality,
            ..
        } => {
            required_tools.insert(ToolKind::DoviTool);
            required_tools.insert(ToolKind::VsPipe);
            required_tools.insert(ToolKind::FelBaker);
            required_tools.insert(ToolKind::Ffms2);
            *video_stages_multiplier += 2;

            match backend {
                FelBakeEncoderBackend::NvEncC => {
                    required_tools.insert(ToolKind::NvEncC);
                    if !hardware.nvencc_available && !hardware.nvenc_available {
                        push_issue(
                            issues,
                            IssueSeverity::Error,
                            "NVENC_UNAVAILABLE",
                            "FEL baking with NVEncC requested, but no compatible NVIDIA GPU was detected.",
                            Some("Switch the FEL baking backend to QSVEncC, VCEEncC, or x265."),
                        );
                    }
                }
                FelBakeEncoderBackend::QsvEncC => {
                    required_tools.insert(ToolKind::QsvEncC);
                    if !hardware.qsvencc_available && !hardware.qsv_available {
                        push_issue(
                            issues,
                            IssueSeverity::Error,
                            "QSVENC_UNAVAILABLE",
                            "FEL baking with QSVEncC requested, but no compatible Intel Arc / QuickSync GPU was detected.",
                            Some("Switch the FEL baking backend to NVEncC, VCEEncC, or x265."),
                        );
                    }
                }
                FelBakeEncoderBackend::VceEncC => {
                    required_tools.insert(ToolKind::VceEncC);
                    if !hardware.vceencc_available && !hardware.amf_available {
                        push_issue(
                            issues,
                            IssueSeverity::Error,
                            "VCEENC_UNAVAILABLE",
                            "FEL baking with VCEEncC requested, but no compatible AMD Radeon GPU was detected.",
                            Some("Switch the FEL baking backend to NVEncC, QSVEncC, or x265."),
                        );
                    }
                }
                FelBakeEncoderBackend::X265 => {
                    required_tools.insert(ToolKind::Ffmpeg);
                }
            }

            let range = backend.quality_range();
            if !range.contains(*quality) {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "INVALID_FEL_QUALITY",
                    format!(
                        "Invalid FEL baking quality value {quality} for {backend:?} (allowed: {:.0}..={:.0}).",
                        range.min, range.max
                    ),
                    Some("Use 14-20 for near-transparent quality."),
                );
            } else if range.integer_only && quality.fract().abs() > 1e-4 {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "FEL_QUALITY_ROUNDED_TO_INT",
                    format!(
                        "Fractional FEL baking quality value {quality} will be rounded to {} for {backend:?} (integer-only).",
                        range.clamp(*quality) as u32
                    ),
                    None,
                );
            }

            if let TrackDetails::Video(v) = &track.details {
                match &v.hdr.dolby_vision {
                    None => {
                        push_issue(
                            issues,
                            IssueSeverity::Warning,
                            "NO_DV_DETECTED",
                            "FEL baking requested, but MediaInfo/ffprobe did not detect Dolby Vision on this track.",
                            None,
                        );
                    }
                    Some(dv) if dv.profile != DolbyVisionProfile::Profile7 => {
                        push_issue(
                            issues,
                            IssueSeverity::Warning,
                            "FEL_BAKE_NON_PROFILE7",
                            format!(
                                "FEL baking requested on Dolby Vision {:?}; only Profile 7 FEL requires baking.",
                                dv.profile
                            ),
                            Some("Use Copy or standard DV processing for non-Profile 7 streams."),
                        );
                    }
                    Some(dv)
                        if dv.enhancement_layer == Some(nexusmuxer_protocol::EnhancementLayerType::Mel) =>
                    {
                        push_issue(
                            issues,
                            IssueSeverity::Warning,
                            "FEL_BAKE_ON_MEL",
                            "This Profile 7 stream is MEL (Minimal Enhancement Layer). Re-encoding is unnecessary because MEL carries no picture data.",
                            Some("Switch to lossless 'Convert DV7 -> 8.1' to save time and preserve exact video quality."),
                        );
                    }
                    _ => {}
                }
            }
        }
        HdrProcessingOp::StripDolbyVisionToHdr10 => {
            required_tools.insert(ToolKind::DoviTool);
            *video_stages_multiplier += 1;
        }
        HdrProcessingOp::StripHdr10Plus => {
            required_tools.insert(ToolKind::Hdr10PlusTool);
            *video_stages_multiplier += 1;
        }
        HdrProcessingOp::ConvertHdr10PlusToDv81 => {
            required_tools.insert(ToolKind::Hdr10PlusTool);
            required_tools.insert(ToolKind::DoviTool);
            *video_stages_multiplier += 1;
            if let TrackDetails::Video(v) = &track.details {
                if !v.hdr.has_hdr10_plus {
                    push_issue(
                        issues,
                        IssueSeverity::Warning,
                        "NO_HDR10PLUS_DETECTED",
                        "HDR10+ -> DV 8.1 conversion requested, but this track does not expose HDR10+ metadata.",
                        None,
                    );
                }
            }
        }
        HdrProcessingOp::InjectRpu {
            rpu_input_index, ..
        } => {
            required_tools.insert(ToolKind::DoviTool);
            *video_stages_multiplier += 1;
            if *rpu_input_index >= graphs.len() {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "INVALID_RPU_INPUT_INDEX",
                    format!("`rpu_input_index` ({rpu_input_index}) is out of bounds for `inputs`."),
                    None,
                );
            } else if graphs[*rpu_input_index].container != ContainerFormat::DolbyVisionRpu {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "UNEXPECTED_RPU_CONTAINER",
                    format!(
                        "Input #{rpu_input_index} specified as RPU has format {:?} (expected DolbyVisionRpu .bin).",
                        graphs[*rpu_input_index].container
                    ),
                    None,
                );
            }
        }
        HdrProcessingOp::InjectHdr10Plus { json_input_index } => {
            required_tools.insert(ToolKind::Hdr10PlusTool);
            *video_stages_multiplier += 1;
            if *json_input_index >= graphs.len() {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "INVALID_HDR10PLUS_INPUT_INDEX",
                    format!("`json_input_index` ({json_input_index}) is out of bounds for `inputs`."),
                    None,
                );
            } else if graphs[*json_input_index].container != ContainerFormat::Hdr10PlusJson {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "UNEXPECTED_HDR10PLUS_CONTAINER",
                    format!(
                        "Input #{json_input_index} specified as HDR10+ JSON has format {:?}.",
                        graphs[*json_input_index].container
                    ),
                    None,
                );
            }
        }
        HdrProcessingOp::ExtractRpuOnly { .. } => {
            required_tools.insert(ToolKind::DoviTool);
        }
        HdrProcessingOp::DemuxDvLayers { .. } => {
            required_tools.insert(ToolKind::DoviTool);
            *video_stages_multiplier += 1;
        }
        HdrProcessingOp::Advanced {
            dolby_vision,
            hdr10_plus,
        } => {
            if matches!(dolby_vision, DvProcessingMode::Keep)
                && matches!(hdr10_plus, Hdr10PlusProcessingMode::Keep)
            {
                return;
            }
            if !matches!(dolby_vision, DvProcessingMode::Keep)
                && matches!(hdr10_plus, Hdr10PlusProcessingMode::ConvertToDv81 { .. })
            {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "CONFLICTING_DV_HDR10PLUS_OPS",
                    "Cannot combine a Dolby Vision modification with 'Convert HDR10+ -> DV 8.1'.",
                    Some("Set Dolby Vision to 'Keep' when generating Dolby Vision 8.1 from HDR10+."),
                );
                return;
            }
            match dolby_vision {
                DvProcessingMode::Keep => {}
                DvProcessingMode::Strip => {
                    required_tools.insert(ToolKind::DoviTool);
                    *video_stages_multiplier += 1;
                }
                DvProcessingMode::ConvertProfile {
                    target_profile,
                    explicit_crop,
                    ..
                } => {
                    required_tools.insert(ToolKind::DoviTool);
                    *video_stages_multiplier += if explicit_crop.is_some_and(|c| !c.is_zero()) {
                        2
                    } else {
                        1
                    };
                    if let TrackDetails::Video(v) = &track.details {
                        if v.hdr.dolby_vision.is_none() {
                            push_issue(
                                issues,
                                IssueSeverity::Warning,
                                "NO_DV_DETECTED",
                                "Dolby Vision profile conversion requested, but MediaInfo/ffprobe did not detect Dolby Vision on this track.",
                                None,
                            );
                        } else if let Some(dv) = &v.hdr.dolby_vision {
                            if dv.profile == DolbyVisionProfile::Profile7
                                && dv.enhancement_layer
                                    == Some(nexusmuxer_protocol::EnhancementLayerType::Fel)
                                && matches!(
                                    target_profile,
                                    DvConvertTargetProfile::Profile81Lossless
                                        | DvConvertTargetProfile::Profile81PreserveMapping
                                        | DvConvertTargetProfile::Profile84Hlg
                                )
                            {
                                push_issue(
                                    issues,
                                    IssueSeverity::Warning,
                                    "DV7_FEL_DISCARD_WARNING",
                                    "This track is Dolby Vision Profile 7 FEL. Converting without baking discards the Enhancement Layer, which can clip brightness/highlights on complex FEL titles.",
                                    Some("Run 'Inspect Complex FEL' or switch target profile to 'Bake DV7 FEL -> 8.1' to preserve the Enhancement Layer."),
                                );
                            }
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
                    let legacy = HdrProcessingOp::BakeDv7FelTo81 {
                        backend: *backend,
                        gpu_device_id: *gpu_device_id,
                        quality: *quality,
                        preset: preset.clone(),
                        crop: *crop,
                        use_vs_resizer: *use_vs_resizer,
                    };
                    validate_hdr_op(
                        &legacy,
                        graphs,
                        track,
                        hardware,
                        required_tools,
                        video_stages_multiplier,
                        issues,
                    );
                }
                DvProcessingMode::InjectRpu {
                    rpu_input_index,
                    crop_rpu,
                    explicit_crop,
                } => {
                    let legacy = HdrProcessingOp::InjectRpu {
                        rpu_input_index: *rpu_input_index,
                        crop_rpu: *crop_rpu,
                        explicit_crop: *explicit_crop,
                    };
                    validate_hdr_op(
                        &legacy,
                        graphs,
                        track,
                        hardware,
                        required_tools,
                        video_stages_multiplier,
                        issues,
                    );
                }
                DvProcessingMode::MuxExternalEl { el_input_index, .. } => {
                    required_tools.insert(ToolKind::DoviTool);
                    *video_stages_multiplier += 1;
                    if *el_input_index >= graphs.len() {
                        push_issue(
                            issues,
                            IssueSeverity::Error,
                            "INVALID_EL_INPUT_INDEX",
                            format!("`el_input_index` ({el_input_index}) is out of bounds for `inputs`."),
                            None,
                        );
                    } else {
                        let el_graph = &graphs[*el_input_index];
                        if !matches!(el_graph.container, ContainerFormat::RawHevc)
                            && !el_graph.tracks.iter().any(|t| t.kind == TrackKind::Video)
                        {
                            push_issue(
                                issues,
                                IssueSeverity::Warning,
                                "UNEXPECTED_EL_CONTAINER",
                                format!(
                                    "Input #{el_input_index} specified as Enhancement Layer has format {:?} (expected HEVC).",
                                    el_graph.container
                                ),
                                None,
                            );
                        }
                    }
                }
            }
            match hdr10_plus {
                Hdr10PlusProcessingMode::Keep => {}
                Hdr10PlusProcessingMode::Strip => {
                    if matches!(dolby_vision, DvProcessingMode::Keep) {
                        required_tools.insert(ToolKind::Hdr10PlusTool);
                        *video_stages_multiplier += 1;
                    }
                }
                Hdr10PlusProcessingMode::InjectJson { json_input_index } => {
                    let legacy = HdrProcessingOp::InjectHdr10Plus {
                        json_input_index: *json_input_index,
                    };
                    validate_hdr_op(
                        &legacy,
                        graphs,
                        track,
                        hardware,
                        required_tools,
                        video_stages_multiplier,
                        issues,
                    );
                }
                Hdr10PlusProcessingMode::ConvertToDv81 { .. } => {
                    let legacy = HdrProcessingOp::ConvertHdr10PlusToDv81;
                    validate_hdr_op(
                        &legacy,
                        graphs,
                        track,
                        hardware,
                        required_tools,
                        video_stages_multiplier,
                        issues,
                    );
                }
            }
        }
    }
}

fn rational_fps_f64(r: Rational) -> Option<f64> {
    if r.num > 0 && r.den > 0 {
        Some(r.num as f64 / r.den as f64)
    } else {
        None
    }
}

fn validate_video_transcode(
    vspec: &VideoTranscodeSpec,
    track: &Track,
    hardware: &HardwareCapabilities,
    required_tools: &mut HashSet<ToolKind>,
    issues: &mut Vec<ValidationIssue>,
) {
    let target_vendor = vspec.backend.vendor();
    match vspec.backend {
        VideoEncoderBackend::NvEncC => {
            required_tools.insert(ToolKind::NvEncC);
            if !hardware.nvencc_available && !hardware.nvenc_available {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "NVENC_UNAVAILABLE",
                    "NVEncC GPU encoding requested, but no compatible NVIDIA GPU was detected.",
                    Some("Check GPUs and drivers with `nexmux hardware`."),
                );
            }
        }
        VideoEncoderBackend::FfmpegNvenc => {
            required_tools.insert(ToolKind::Ffmpeg);
            if !hardware.ffmpeg_nvenc_available {
                if let Some(reason) = &hardware.ffmpeg_nvenc_error {
                    let suggestion = if hardware.nvencc_available {
                        "Switch Encoder Backend to NVEncC64 (works on your current driver) or update your NVIDIA driver."
                    } else {
                        "Update your NVIDIA driver to meet FFmpeg's minimum NVENC API requirement."
                    };
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "FFMPEG_NVENC_DRIVER_INCOMPATIBLE",
                        reason.clone(),
                        Some(suggestion),
                    );
                } else {
                    let suggestion = if hardware.nvencc_available {
                        "Switch Encoder Backend to NVEncC64 or check GPU and drivers with `nexmux hardware`."
                    } else {
                        "Check GPU and drivers with `nexmux hardware`."
                    };
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "FFMPEG_NVENC_UNAVAILABLE",
                        "FFmpeg NVENC encoding requested, but FFmpeg NVENC is not available on this system.",
                        Some(suggestion),
                    );
                }
            }
            if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "FFMPEG_NVENC_NO_DYNAMIC_HDR",
                    "FFmpeg NVENC does not natively inject Dolby Vision RPU or HDR10+ during encoding.",
                    Some("Set `backend: nv_enc_c` (NVEncC64) to preserve Dolby Vision 8.1 and HDR10+."),
                );
            }
        }
        VideoEncoderBackend::QsvEncC => {
            required_tools.insert(ToolKind::QsvEncC);
            if !hardware.qsvencc_available && !hardware.qsv_available {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "QSVENC_UNAVAILABLE",
                    "QSVEncC GPU encoding requested, but no compatible Intel Arc / QuickSync GPU was detected.",
                    Some("Check GPUs and Intel graphics drivers with `nexmux hardware`."),
                );
            }
        }
        VideoEncoderBackend::FfmpegQsv => {
            required_tools.insert(ToolKind::Ffmpeg);
            if !hardware.qsv_available {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "FFMPEG_QSV_UNAVAILABLE",
                    "FFmpeg QSV encoding requested, but Intel QuickSync is not available on this system.",
                    Some("Check GPU and drivers with `nexmux hardware`."),
                );
            }
            if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "FFMPEG_QSV_NO_DYNAMIC_HDR",
                    "FFmpeg QSV does not natively inject Dolby Vision RPU or HDR10+ during encoding.",
                    Some("Set `backend: qsv_enc_c` (QSVEncC64) to preserve Dolby Vision 8.1 and HDR10+."),
                );
            }
        }
        VideoEncoderBackend::VceEncC => {
            required_tools.insert(ToolKind::VceEncC);
            if !hardware.vceencc_available && !hardware.amf_available {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "VCEENC_UNAVAILABLE",
                    "VCEEncC GPU encoding requested, but no compatible AMD Radeon GPU was detected.",
                    Some("Check GPUs and AMD Adrenalin drivers with `nexmux hardware`."),
                );
            }
        }
        VideoEncoderBackend::FfmpegAmf => {
            required_tools.insert(ToolKind::Ffmpeg);
            if !hardware.amf_available {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "FFMPEG_AMF_UNAVAILABLE",
                    "FFmpeg AMF encoding requested, but AMD AMF is not available on this system.",
                    Some("Check GPU and drivers with `nexmux hardware`."),
                );
            }
            if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "FFMPEG_AMF_NO_DYNAMIC_HDR",
                    "FFmpeg AMF does not natively inject Dolby Vision RPU or HDR10+ during encoding.",
                    Some("Set `backend: vce_enc_c` (VCEEncC64) to preserve Dolby Vision 8.1 and HDR10+."),
                );
            }
        }
        VideoEncoderBackend::FfmpegCpu => {
            required_tools.insert(ToolKind::Ffmpeg);
            if vspec.codec == TargetVideoCodec::Av1 {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "CPU_AV1_UNSUPPORTED",
                    "CPU software encoder (x264/x265) supports HEVC (x265) and H.264 (x264), not AV1.",
                    Some("Select HEVC (x265) or H.264 (x264), or use a hardware GPU encoder that supports AV1."),
                );
            }
            if vspec.codec == TargetVideoCodec::H264
                && vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr
            {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "H264_DYNAMIC_HDR_UNSUPPORTED",
                    "Dolby Vision / HDR10+ dynamic metadata injection is only supported with 10-bit HEVC (x265), not H.264 (x264).",
                    Some("Switch codec to HEVC (x265) 10-bit or set HDR handling to SDR."),
                );
            }
        }
    }

    if vspec.bit_depth != 8 && vspec.bit_depth != 10 {
        push_issue(
            issues,
            IssueSeverity::Error,
            "INVALID_BIT_DEPTH",
            format!(
                "Bit depth {} is not supported (allowed values: 8 or 10).",
                vspec.bit_depth
            ),
            Some("Use 10 for HDR/Dolby Vision streams or 8 for standard SDR."),
        );
    }

    if vspec.codec == TargetVideoCodec::H264 && vspec.bit_depth > 8 {
        if let Some(vendor) = target_vendor {
            push_issue(
                issues,
                IssueSeverity::Error,
                "H264_10BIT_UNSUPPORTED_GPU",
                format!(
                    "{} H.264 hardware encoders do not support 10-bit encoding.",
                    vendor.display_name()
                ),
                Some("Use `codec: hevc` or `codec: av1` for 10-bit, or set `bit_depth: 8`."),
            );
        } else {
            push_issue(
                issues,
                IssueSeverity::Warning,
                "H264_10BIT_COMPAT_WARNING",
                "10-bit H.264 (x264 high10) has limited compatibility on hardware players and Smart TVs.",
                Some("Use 8-bit for H.264 or switch to 10-bit HEVC (x265) for wide hardware compatibility."),
            );
        }
    }

    match vspec.rate_control {
        VideoRateControl::ConstantQuality { value } => {
            let range = vspec.backend.quality_range(vspec.codec);
            if !range.contains(value) {
                let fix = format!(
                    "Set a quality value between {:.0} and {:.0} (typical balanced range: 18-24).",
                    range.min, range.max
                );
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "INVALID_VIDEO_QUALITY",
                    format!(
                        "Constant quality value {value} is out of range for {:?} {:?} (allowed: {:.0}..={:.0}).",
                        vspec.backend, vspec.codec, range.min, range.max
                    ),
                    Some(&fix),
                );
            } else if range.integer_only && value.fract().abs() > 1e-4 {
                push_issue(
                    issues,
                    IssueSeverity::Warning,
                    "VIDEO_QUALITY_ROUNDED_TO_INT",
                    format!(
                        "Fractional quality value {value} will be rounded to {} for {:?} (integer-only).",
                        range.clamp(value) as u32,
                        vspec.backend
                    ),
                    None,
                );
            }
        }
        VideoRateControl::AverageBitrate { kbps } => {
            if kbps == 0 {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "INVALID_VIDEO_BITRATE",
                    "Target average video bitrate must be at least 1 kbps (got 0 kbps).",
                    Some("Enter a positive bitrate in kbps (e.g. 12000 for 12 Mbps), or switch rate control to Constant Quality."),
                );
            }
        }
    }

    if let Some(target_fps) = vspec.target_fps {
        let Some(target_val) = rational_fps_f64(target_fps).filter(|&v| (1.0..=240.0).contains(&v))
        else {
            push_issue(
                issues,
                IssueSeverity::Error,
                "VIDEO_FPS_INVALID",
                format!(
                    "Invalid GPU target frame rate ({}/{}); expected a value between 1 and 240 fps.",
                    target_fps.num, target_fps.den
                ),
                Some("Choose a standard FPS preset or enter a valid custom frame rate between 1 and 240 fps."),
            );
            return;
        };

        let source_fps_opt = match &track.details {
            TrackDetails::Video(v) => v
                .frame_rate
                .filter(|r| crate::inspector::is_sane_video_fps(*r)),
            _ => None,
        };
        let source_val_opt = source_fps_opt.and_then(rational_fps_f64);

        match vspec.fps_mode {
            VideoFpsChangeMode::KeepDuration => {
                let has_dynamic_hdr = matches!(
                    &track.details,
                    TrackDetails::Video(v) if v.hdr.dolby_vision.is_some() || v.hdr.has_hdr10_plus
                );
                let fps_differs = source_val_opt
                    .is_some_and(|src| ((target_val - src) / src).abs() > 1e-4);
                if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr
                    && has_dynamic_hdr
                    && fps_differs
                {
                    push_issue(
                        issues,
                        IssueSeverity::Warning,
                        "VIDEO_FPS_KEEP_DURATION_DYNAMIC_HDR_MISMATCH",
                        "Keeping original duration while changing FPS duplicates or drops frames, which desynchronizes per-frame Dolby Vision RPU and HDR10+ metadata.",
                        Some("Use 'Change duration (1:1 frames)' mode or switch HDR handling to 'Static HDR10 only'."),
                    );
                }
            }
            VideoFpsChangeMode::ChangeDuration => {
                if let Some(src_val) = source_val_opt {
                    let speed_factor = target_val / src_val;
                    if !(0.05..=20.0).contains(&speed_factor) {
                        push_issue(
                            issues,
                            IssueSeverity::Error,
                            "VIDEO_FPS_RATIO_OUT_OF_RANGE",
                            format!(
                                "Video FPS speed factor ({speed_factor:.3}x) is outside the supported recalibration range (0.05x-20.0x)."
                            ),
                            Some("Choose a target FPS closer to the source frame rate or use 'Keep original duration' mode."),
                        );
                    } else if !(0.25..=4.0).contains(&speed_factor) {
                        push_issue(
                            issues,
                            IssueSeverity::Warning,
                            "VIDEO_FPS_EXTREME_RATIO",
                            format!(
                                "Video FPS speed factor ({speed_factor:.3}x) is extreme and may noticeably degrade recalibrated audio quality."
                            ),
                            None,
                        );
                    }
                } else {
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "VIDEO_FPS_SOURCE_UNKNOWN",
                        "Cannot change video duration and recalibrate companion tracks because the source video frame rate could not be detected.",
                        Some("Use 'Keep original duration' mode or verify the source stream with Info tool."),
                    );
                }
            }
        }
    }

    if let Some(target_vendor) = target_vendor {
        let vendor_gpus: Vec<_> = hardware
            .gpus
            .iter()
            .filter(|g| g.vendor == target_vendor)
            .collect();

        if let Some(gpu_id) = vspec.gpu_device_id {
            // Intel QSVEncC device IDs are 1-based, so treat 0 as auto/default.
            let ignore_zero_for_qsv =
                target_vendor == nexusmuxer_protocol::GpuVendor::Intel && gpu_id == 0;
            if !ignore_zero_for_qsv
                && !vendor_gpus.is_empty()
                && !vendor_gpus.iter().any(|g| g.device_id == gpu_id)
            {
                push_issue(
                    issues,
                    IssueSeverity::Error,
                    "INVALID_GPU_DEVICE_ID",
                    format!(
                        "{} GPU device_id #{gpu_id} was not found among detected {} GPUs.",
                        target_vendor.display_name(),
                        target_vendor.display_name()
                    ),
                    Some("Leave `gpu_device_id: null` to auto-select, or check `nexmux hardware`."),
                );
            }
        }

        let selected_gpu = vspec
            .gpu_device_id
            .filter(|&id| !(target_vendor == nexusmuxer_protocol::GpuVendor::Intel && id == 0))
            .and_then(|id| vendor_gpus.iter().copied().find(|g| g.device_id == id))
            .or_else(|| vendor_gpus.first().copied());

        if let Some(gpu) = selected_gpu {
            match vspec.codec {
                TargetVideoCodec::Av1 if !gpu.supports_av1 => {
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "GPU_NO_AV1_ENCODE",
                        format!(
                            "GPU '{}' does not support AV1 hardware encoding.",
                            gpu.name
                        ),
                        Some("Select 10-bit `codec: hevc`."),
                    );
                }
                TargetVideoCodec::Hevc if vspec.bit_depth == 10 && !gpu.supports_hevc_10bit => {
                    push_issue(
                        issues,
                        IssueSeverity::Warning,
                        "GPU_HEVC_10BIT_UNCONFIRMED",
                        format!(
                            "HEVC 10-bit support on '{}' was not confirmed by hardware probing.",
                            gpu.name
                        ),
                        None,
                    );
                }
                TargetVideoCodec::Hevc if !gpu.supports_hevc => {
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "GPU_NO_HEVC_ENCODE",
                        format!(
                            "GPU '{}' does not support HEVC hardware encoding.",
                            gpu.name
                        ),
                        Some("Select `codec: h264` or choose a different GPU encoder."),
                    );
                }
                TargetVideoCodec::H264 if !gpu.supports_h264 => {
                    push_issue(
                        issues,
                        IssueSeverity::Error,
                        "GPU_NO_H264_ENCODE",
                        format!(
                            "GPU '{}' does not support H.264 hardware encoding.",
                            gpu.name
                        ),
                        None,
                    );
                }
                _ => {}
            }
        }
    }

    if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr
        && (vspec.codec == TargetVideoCodec::Hevc || vspec.backend.is_gpu())
    {
        if let TrackDetails::Video(v) = &track.details {
            if v.hdr.dolby_vision.is_some() {
                required_tools.insert(ToolKind::DoviTool);
            }
            if v.hdr.has_hdr10_plus {
                required_tools.insert(ToolKind::Hdr10PlusTool);
            }
        }
    }
}

fn validate_audio_transcode(
    output: &JobOutputMode,
    aspec: &AudioTranscodeSpec,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Some(ch) = aspec.channels {
        if aspec.target_codec == TargetAudioCodec::Ac3 && ch > 6 {
            push_issue(
                issues,
                IssueSeverity::Warning,
                "AC3_MAX_51_CHANNELS",
                format!("AC3 supports at most 6 channels (5.1), requested {ch}: audio will be downmixed to 5.1."),
                Some("Use `eac3` if you want to keep 7.1 (8 channels)."),
            );
        }
    }

    if let JobOutputMode::Mux {
        target_container: ContainerFormat::WebM,
        ..
    } = output
    {
        if aspec.target_codec != TargetAudioCodec::Opus {
            push_issue(
                issues,
                IssueSeverity::Error,
                "WEBM_REQUIRES_OPUS",
                format!(
                    "Target audio codec {:?} is not compatible with WebM container.",
                    aspec.target_codec
                ),
                Some("Use `target_codec: opus` for WebM."),
            );
        }
    }
}

/// Returns `true` only when an audio track carries an extractable core substream
/// (extended DTS such as DTS-HD MA / HRA / DTS:X / DTS-ES for `dca_core`,
/// or Dolby TrueHD with Atmos / extension substream for `truehd_core`).
pub fn track_has_extractable_audio_core(track: &Track) -> bool {
    if track.kind != TrackKind::Audio {
        return false;
    }
    let TrackDetails::Audio(a) = &track.details else {
        return false;
    };
    let codec_text = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    let mut mi_format_parts = Vec::new();
    if let Some(mi_txt) = &track.mediainfo_text {
        for raw_line in mi_txt.lines() {
            let Some((key, value)) = raw_line.split_once(':') else {
                continue;
            };
            let key_low = key.trim().to_ascii_lowercase();
            if key_low.starts_with("format")
                || key_low == "commercial name"
                || key_low.starts_with("codec id")
            {
                mi_format_parts.push(value.trim());
            }
        }
    }
    let format_text = format!(
        "{codec_text} {}",
        mi_format_parts.join(" ").to_ascii_lowercase()
    );

    if codec_text.contains("dts") || codec_text.contains("dca") {
        if contains_word(&format_text, "express") || contains_word(&format_text, "lbr") {
            return false;
        }
        if a.is_lossless || a.has_dts_x {
            return true;
        }
        return [
            "dts-hd",
            "dtshd",
            "dts hd",
            "dts:x",
            "master audio",
            "high resolution",
            "hra",
            "xll",
            "xbr",
            "x96",
            "xch",
            "xxch",
            "96/24",
            "dts-es",
            "dts es",
            "es discrete",
            "es matrix",
        ]
        .iter()
        .any(|needle| {
            if needle.contains(' ') || needle.contains('-') || needle.contains(':') || needle.contains('/') {
                format_text.contains(needle)
            } else {
                contains_word(&format_text, needle)
            }
        });
    }

    if codec_text.contains("truehd") || codec_text.contains("mlp") {
        return a.has_atmos
            || contains_word(&format_text, "atmos")
            || format_text.contains("16-ch");
    }

    false
}

fn contains_word(haystack: &str, word: &str) -> bool {
    let h = haystack.as_bytes();
    let w = word.as_bytes();
    if w.is_empty() || w.len() > h.len() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let idx = start + pos;
        let end = idx + w.len();
        let before_ok = idx == 0 || !h[idx - 1].is_ascii_alphanumeric();
        let after_ok = end == h.len() || !h[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn validate_extract_audio_core(track: &Track, issues: &mut Vec<ValidationIssue>) {
    if !track_has_extractable_audio_core(track) {
        push_issue(
            issues,
            IssueSeverity::Warning,
            "CORE_EXTRACT_UNUSUAL_CODEC",
            format!(
                "ExtractAudioCore requested on track #{} ({}): this audio stream does not appear to contain an extractable core substream (expected extended DTS such as DTS-HD MA/HRA/DTS:X/DTS-ES or Dolby TrueHD Atmos).",
                track.index, track.codec_name
            ),
            None,
        );
    }
}

fn estimate_output_bytes(spec: &JobSpec, total_input_bytes: u64, audio_transcode_count: u64) -> u64 {
    let has_video_transcode = spec
        .track_ops
        .iter()
        .any(|op| matches!(op.action, TrackAction::TranscodeVideo(_)));
    let has_fel_bake = spec.track_ops.iter().any(|op| {
        matches!(
            op.action,
            TrackAction::ProcessHdr(HdrProcessingOp::BakeDv7FelTo81 { .. })
                | TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
                    dolby_vision: DvProcessingMode::BakeDv7FelTo81 { .. },
                    ..
                })
        )
    });

    let base = if has_fel_bake {
        // High-quality Profile 8.1 bake estimate (~55% of source remux size)
        (total_input_bytes as f64 * 0.55) as u64
    } else if has_video_transcode {
        // Conservative estimate for GPU encoding (~45% of source remux size)
        (total_input_bytes as f64 * 0.45) as u64
    } else {
        total_input_bytes
    };

    base.saturating_add(audio_transcode_count * 700 * 1024 * 1024)
}

fn estimate_peak_scratch_bytes(
    _spec: &JobSpec,
    total_input_bytes: u64,
    video_stages_multiplier: u64,
    audio_transcode_count: u64,
    mp4_uses_mp4box: bool,
) -> u64 {
    let video_scratch = total_input_bytes.saturating_mul(video_stages_multiplier);
    let audio_scratch = audio_transcode_count.saturating_mul(2 * 1024 * 1024 * 1024);

    let mp4_extra = if mp4_uses_mp4box && video_stages_multiplier == 0 {
        total_input_bytes
    } else {
        0
    };

    video_scratch
        .saturating_add(audio_scratch)
        .saturating_add(mp4_extra)
}

fn push_issue(
    issues: &mut Vec<ValidationIssue>,
    severity: IssueSeverity,
    code: &str,
    message: impl Into<String>,
    suggested_fix: Option<&str>,
) {
    issues.push(ValidationIssue {
        severity,
        code: code.to_string(),
        message: message.into(),
        suggested_fix: suggested_fix.map(ToString::to_string),
    });
}

fn build_report(
    issues: Vec<ValidationIssue>,
    estimated_peak_scratch_bytes: u64,
    estimated_output_bytes: u64,
) -> ValidationReport {
    let is_valid = !issues.iter().any(|i| i.severity == IssueSeverity::Error);
    ValidationReport {
        is_valid,
        estimated_peak_scratch_bytes,
        estimated_output_bytes,
        issues,
    }
}

fn bytes_to_gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexusmuxer_protocol::Mp4DvMuxerMode;
    use nexusmuxer_protocol::{
        AudioTrackDetails, CleanupPolicy, DolbyVisionInfo, HdrInfo, SubtitleFormat,
        SubtitleTrackDetails, TrackOperation, VideoTrackDetails,
    };

    fn sample_mkv_graph() -> MediaGraph {
        MediaGraph {
            path: PathBuf::from("movie.mkv"),
            container: ContainerFormat::Matroska,
            file_size_bytes: 500 * 1024 * 1024,
            duration_ms: Some(6_000_000),
            overall_bitrate_bps: None,
            title: Some("Sample".into()),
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
                        frame_rate: None,
                        bit_depth: Some(10),
                        color_primaries: None,
                        transfer_characteristics: None,
                        matrix_coefficients: None,
                        hdr: HdrInfo {
                            is_hdr10: true,
                            dolby_vision: Some(DolbyVisionInfo {
                                profile: DolbyVisionProfile::Profile7,
                                codec_string: Some("dvhe.07.06".into()),
                                enhancement_layer: None,
                                has_rpu: true,
                                bl_signal_compatibility_id: Some(1),
                            }),
                            ..Default::default()
                        },
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 1,
                    container_track_id: Some(1),
                    ffprobe_stream_index: Some(1),
                    kind: TrackKind::Audio,
                    codec_id: "A_DTS".into(),
                    codec_name: "DTS-HD Master Audio".into(),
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

    fn all_tools() -> HashMap<ToolKind, PathBuf> {
        ToolKind::ALL
            .iter()
            .map(|&k| (k, PathBuf::from(k.windows_filename())))
            .collect()
    }

    #[test]
    fn flags_dts_and_pgs_incompatible_with_mp4() {
        let graph = sample_mkv_graph();
        let spec = JobSpec {
            job_id: "t1".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: std::env::temp_dir().join("out.mp4"),
                target_container: ContainerFormat::Mp4,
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

        let report = JobValidator::validate(
            &spec,
            &[graph],
            &all_tools(),
            &HardwareCapabilities::default(),
            &std::env::temp_dir(),
        );
        assert!(!report.is_valid);
        assert!(report.issues.iter().any(|i| i.code == "MP4_DTS_INCOMPATIBLE"));
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "MP4_GRAPHICAL_SUB_INCOMPATIBLE"));
    }

    #[test]
    fn validates_dv7_to_81_plus_eac3_mkv_cleanly() {
        let graph = sample_mkv_graph();
        let spec = JobSpec {
            job_id: "t2".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: std::env::temp_dir().join("out_dv81.mkv"),
                target_container: ContainerFormat::Matroska,
                title: Some("Clean".into()),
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
                },
                TrackOperation {
                    source_input_index: 0,
                    source_track_index: 1,
                    action: TrackAction::TranscodeAudio(AudioTranscodeSpec {
                        target_codec: TargetAudioCodec::Eac3,
                        bitrate_kbps: Some(1536),
                        channels: Some(6),
                        sample_rate_hz: Some(48000),
                        speed_conversion: None,
                    }),
                    override_language: Some("ita".into()),
                    override_title: Some("Italian E-AC3".into()),
                    set_default: Some(true),
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                },
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: true,
        };

        let report = JobValidator::validate(
            &spec,
            &[graph],
            &all_tools(),
            &HardwareCapabilities::default(),
            &std::env::temp_dir(),
        );
        assert!(report.is_valid, "Unexpected issues: {:?}", report.issues);
    }

    #[test]
    fn demux_without_dv_or_hdr10plus_remains_valid_with_info_notes() {
        let mut graph = sample_mkv_graph();
        if let TrackDetails::Video(ref mut v) = graph.tracks[0].details {
            v.hdr = HdrInfo::default();
        }
        let spec = JobSpec {
            job_id: "t_demux_sdr".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: std::env::temp_dir(),
                filename_prefix: Some("sdr_demux".into()),
                extract_chapters: false,
                extract_attachments: false,
                extract_rpu: true,
                extract_hdr10_plus: true,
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

        let mut minimal_tools = HashMap::new();
        minimal_tools.insert(ToolKind::MkvExtract, PathBuf::from("mkvextract.exe"));

        let report = JobValidator::validate(
            &spec,
            &[graph],
            &minimal_tools,
            &HardwareCapabilities::default(),
            &std::env::temp_dir(),
        );
        assert!(report.is_valid, "Unexpected issues: {:?}", report.issues);
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "DEMUX_NO_DV_DETECTED" && i.severity == IssueSeverity::Info));
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "DEMUX_NO_HDR10PLUS_DETECTED" && i.severity == IssueSeverity::Info));
    }

    #[test]
    fn demux_audio_only_does_not_require_hdr_tools_or_emit_hdr_notes() {
        let graph = sample_mkv_graph();
        let spec = JobSpec {
            job_id: "t_demux_audio_only".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Demux {
                output_dir: std::env::temp_dir(),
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

        let mut minimal_tools = HashMap::new();
        minimal_tools.insert(ToolKind::MkvExtract, PathBuf::from("mkvextract.exe"));

        let report = JobValidator::validate(
            &spec,
            &[graph],
            &minimal_tools,
            &HardwareCapabilities::default(),
            &std::env::temp_dir(),
        );
        assert!(report.is_valid, "Unexpected issues: {:?}", report.issues);
        assert!(!report
            .issues
            .iter()
            .any(|i| i.code.starts_with("DEMUX_NO_") || i.code == "MISSING_TOOL"));
    }

    #[test]
    fn validates_intel_qsvencc_and_amd_vceencc_and_warns_on_ffmpeg_dynamic_hdr() {
        use nexusmuxer_protocol::{GpuDeviceInfo, GpuVendor, VideoCropMode, VideoRateControl};

        let graph = sample_mkv_graph();
        let mut tools = HashMap::new();
        tools.insert(ToolKind::MkvMerge, PathBuf::from("mkvmerge.exe"));
        tools.insert(ToolKind::DoviTool, PathBuf::from("dovi_tool.exe"));
        tools.insert(ToolKind::Hdr10PlusTool, PathBuf::from("hdr10plus_tool.exe"));
        tools.insert(ToolKind::QsvEncC, PathBuf::from("QSVEncC64.exe"));
        tools.insert(ToolKind::VceEncC, PathBuf::from("VCEEncC64.exe"));
        tools.insert(ToolKind::Ffmpeg, PathBuf::from("ffmpeg.exe"));

        let hw = HardwareCapabilities {
            qsv_available: true,
            qsvencc_available: true,
            amf_available: true,
            vceencc_available: true,
            gpus: vec![
                GpuDeviceInfo {
                    device_id: 1,
                    vendor: GpuVendor::Intel,
                    name: "Intel Arc A770".into(),
                    vram_mb: Some(16384),
                    driver_version: None,
                    supports_h264: true,
                    supports_hevc: true,
                    supports_hevc_10bit: true,
                    supports_av1: true,
                    supports_dynamic_hdr_encode: true,
                    supports_h264_decode: true,
                    supports_hevc_decode: true,
                    supports_hevc_10bit_decode: true,
                    supports_av1_decode: true,
                    supports_vp9_decode: true,
                    is_integrated: false,
                },
                GpuDeviceInfo {
                    device_id: 0,
                    vendor: GpuVendor::Amd,
                    name: "AMD Radeon RX 6800 XT".into(),
                    vram_mb: Some(16384),
                    driver_version: None,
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
                    is_integrated: false,
                },
            ],
            ..Default::default()
        };

        let make_spec = |backend: VideoEncoderBackend, codec: TargetVideoCodec, gpu_id: Option<u32>| JobSpec {
            job_id: "t_gpu".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: std::env::temp_dir().join("out.mkv"),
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
                    gpu_device_id: gpu_id,
                    rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                    preset: None,
                    bit_depth: 10,
                    hdr_mode: VideoHdrEncodeMode::PreserveDynamicHdr,
                    crop: VideoCropMode::AutoHw,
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

        // QSVEncC AV1 with gpu_device_id=Some(0) (auto) succeeds
        let rep_qsv = JobValidator::validate(
            &make_spec(VideoEncoderBackend::QsvEncC, TargetVideoCodec::Av1, Some(0)),
            std::slice::from_ref(&graph),
            &tools,
            &hw,
            &std::env::temp_dir(),
        );
        assert!(rep_qsv.is_valid, "Unexpected issues: {:?}", rep_qsv.issues);

        // VCEEncC AV1 on RX 6800 XT (no AV1 encode) reports GPU_NO_AV1_ENCODE
        let rep_amd = JobValidator::validate(
            &make_spec(VideoEncoderBackend::VceEncC, TargetVideoCodec::Av1, Some(0)),
            std::slice::from_ref(&graph),
            &tools,
            &hw,
            &std::env::temp_dir(),
        );
        assert!(!rep_amd.is_valid);
        assert!(rep_amd.issues.iter().any(|i| i.code == "GPU_NO_AV1_ENCODE"));

        // FFmpeg QSV with PreserveDynamicHdr emits warning
        let rep_ff_qsv = JobValidator::validate(
            &make_spec(VideoEncoderBackend::FfmpegQsv, TargetVideoCodec::Hevc, None),
            &[graph],
            &tools,
            &hw,
            &std::env::temp_dir(),
        );
        assert!(rep_ff_qsv
            .issues
            .iter()
            .any(|i| i.code == "FFMPEG_QSV_NO_DYNAMIC_HDR"));
    }

    #[test]
    fn validates_dv7_fel_discard_warning_and_bake_requirements() {
        let mut graph = sample_mkv_graph();
        if let TrackDetails::Video(v) = &mut graph.tracks[0].details {
            v.hdr.dolby_vision.as_mut().unwrap().enhancement_layer =
                Some(nexusmuxer_protocol::EnhancementLayerType::Fel);
        }

        let mut tools = HashMap::new();
        tools.insert(ToolKind::MkvMerge, PathBuf::from("mkvmerge.exe"));
        tools.insert(ToolKind::Ffmpeg, PathBuf::from("ffmpeg.exe"));
        tools.insert(ToolKind::DoviTool, PathBuf::from("dovi_tool.exe"));
        let hw = HardwareCapabilities::default();

        // Simple conversion on FEL emits DV7_FEL_DISCARD_WARNING
        let conv_spec = JobSpec {
            job_id: "fel_warn".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from("out.mkv"),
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
                action: TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 {
                    crop_rpu: true,
                    explicit_crop: None,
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
        let rep_warn = JobValidator::validate(&conv_spec, std::slice::from_ref(&graph), &tools, &hw, &std::env::temp_dir());
        assert!(rep_warn.issues.iter().any(|i| i.code == "DV7_FEL_DISCARD_WARNING"));

        // Baking without VapourSynth/felbaker/ffms2 reports missing tools
        let bake_spec = JobSpec {
            job_id: "fel_bake_missing".into(),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::ProcessHdr(HdrProcessingOp::BakeDv7FelTo81 {
                    backend: FelBakeEncoderBackend::X265,
                    gpu_device_id: None,
                    quality: 18.0,
                    preset: Some("slow".into()),
                    crop: nexusmuxer_protocol::VideoCropMode::None,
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
            ..conv_spec
        };
        let rep_missing = JobValidator::validate(&bake_spec, std::slice::from_ref(&graph), &tools, &hw, &std::env::temp_dir());
        assert!(!rep_missing.is_valid);
        assert!(rep_missing.issues.iter().any(|i| i.code == "MISSING_TOOL" && i.message.contains("vspipe.exe")));
        assert!(rep_missing.issues.iter().any(|i| i.code == "MISSING_TOOL" && i.message.contains("felbaker.dll")));
        assert!(rep_missing.issues.iter().any(|i| i.code == "MISSING_TOOL" && i.message.contains("ffms2.dll")));

        // With all tools present and X265 backend, validation passes
        tools.insert(ToolKind::VsPipe, PathBuf::from("vspipe.exe"));
        tools.insert(ToolKind::FelBaker, PathBuf::from("felbaker.dll"));
        tools.insert(ToolKind::Ffms2, PathBuf::from("ffms2.dll"));
        let rep_ok = JobValidator::validate(&bake_spec, &[graph], &tools, &hw, &std::env::temp_dir());
        assert!(rep_ok.is_valid, "Unexpected issues: {:?}", rep_ok.issues);
    }

    #[test]
    fn audio_core_detection_matches_only_extended_dts_and_truehd_atmos() {
        let make_audio = |codec_id: &str,
                          codec_name: &str,
                          is_lossless: bool,
                          has_atmos: bool,
                          has_dts_x: bool,
                          mediainfo_text: Option<&str>| Track {
            index: 1,
            container_track_id: Some(2),
            ffprobe_stream_index: Some(1),
            kind: TrackKind::Audio,
            codec_id: codec_id.into(),
            codec_name: codec_name.into(),
            language: Some("eng".into()),
            title: None,
            is_default: true,
            is_forced: false,
            flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
            delay_ms: 0,
            bitrate_bps: None,
            details: TrackDetails::Audio(nexusmuxer_protocol::AudioTrackDetails {
                channels: 6,
                channel_layout: Some("5.1".into()),
                sample_rate_hz: Some(48_000),
                is_lossless,
                has_atmos,
                has_dts_x,
                dialnorm_db: None,
            }),
            mediainfo_text: mediainfo_text.map(ToString::to_string),
        };

        // Positive cases
        assert!(track_has_extractable_audio_core(&make_audio(
            "A_DTS", "DTS-HD Master Audio", true, false, false, None
        )));
        assert!(track_has_extractable_audio_core(&make_audio(
            "A_DTS", "DTS:X", true, false, true, None
        )));
        assert!(track_has_extractable_audio_core(&make_audio(
            "A_DTS", "DTS", false, false, false,
            Some("Format : DTS XBR\nCommercial name : DTS-HD High Resolution Audio")
        )));
        assert!(track_has_extractable_audio_core(&make_audio(
            "A_DTS", "DTS", false, false, false,
            Some("Format : DTS\nFormat/Info : Digital Theater Systems\nFormat profile : ES Discrete")
        )));
        assert!(track_has_extractable_audio_core(&make_audio(
            "A_DTS", "DTS-ES", false, false, false, None
        )));
        assert!(track_has_extractable_audio_core(&make_audio(
            "A_TRUEHD", "TrueHD with Dolby Atmos", true, true, false, None
        )));
        assert!(track_has_extractable_audio_core(&make_audio(
            "A_TRUEHD", "MLP FBA", true, false, false,
            Some("Format : MLP FBA 16-ch\nCommercial name : Dolby TrueHD with Dolby Atmos")
        )));

        // Negative cases (including misleading Title text containing Atmos / Master Audio)
        assert!(!track_has_extractable_audio_core(&make_audio(
            "A_DTS", "DTS", false, false, false,
            Some("Format : DTS\nTitle : Fake Master Audio Atmos Track")
        )));
        assert!(!track_has_extractable_audio_core(&make_audio(
            "A_DTS", "DTS Express", false, false, false,
            Some("Format : DTS\nFormat profile : LBR\nCommercial name : DTS Express")
        )));
        assert!(!track_has_extractable_audio_core(&make_audio(
            "A_TRUEHD", "TrueHD", true, false, false,
            Some("Format : MLP FBA\nCommercial name : Dolby TrueHD\nTitle : Stereo Atmos Mix")
        )));
        assert!(!track_has_extractable_audio_core(&make_audio(
            "A_EAC3", "Dolby Digital Plus with Dolby Atmos", false, true, false, None
        )));
        assert!(!track_has_extractable_audio_core(&make_audio(
            "A_AC3", "AC3", false, false, false, None
        )));
        assert!(!track_has_extractable_audio_core(&make_audio(
            "A_AAC", "AAC", false, false, false, None
        )));
        assert!(!track_has_extractable_audio_core(&make_audio(
            "A_FLAC", "FLAC", true, false, false, None
        )));
    }

    #[test]
    fn validates_ffmpeg_nvenc_runtime_availability_separately_from_nvencc() {
        use nexusmuxer_protocol::{GpuDeviceInfo, GpuVendor, VideoCropMode, VideoRateControl};

        let mut graph = sample_mkv_graph();
        graph.tracks[0].details = TrackDetails::Video(VideoTrackDetails {
            width: 716,
            height: 576,
            frame_rate: None,
            bit_depth: Some(8),
            color_primaries: None,
            transfer_characteristics: None,
            matrix_coefficients: None,
            hdr: HdrInfo::default(),
        });

        let scratch = std::env::temp_dir();
        let mut tools = HashMap::new();
        tools.insert(ToolKind::MkvMerge, PathBuf::from("mkvmerge.exe"));
        tools.insert(ToolKind::Ffmpeg, PathBuf::from("ffmpeg.exe"));
        tools.insert(ToolKind::NvEncC, PathBuf::from("NVEncC64.exe"));

        let err_msg = "FFmpeg NVENC requires NVENC API 13.1 (NVIDIA driver >= 610.00); installed driver 591.44 supports API 13.0. Use NVEncC64 or update your NVIDIA driver.";
        let incompatible_hw = HardwareCapabilities {
            cuda_available: true,
            nvdec_available: true,
            nvenc_available: true,
            nvencc_available: true,
            ffmpeg_nvenc_available: false,
            ffmpeg_nvenc_error: Some(err_msg.into()),
            gpus: vec![GpuDeviceInfo {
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
            }],
            ..Default::default()
        };

        let make_spec = |backend: VideoEncoderBackend| JobSpec {
            job_id: "t_ff_nvenc".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: scratch.join("out_ff_nvenc.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(scratch.clone()),
            track_ops: vec![TrackOperation {
                source_input_index: 0,
                source_track_index: 0,
                action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                    backend,
                    codec: TargetVideoCodec::Hevc,
                    gpu_device_id: Some(0),
                    rate_control: VideoRateControl::ConstantQuality { value: 20.0 },
                    preset: Some("p3".into()),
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

        let rep_incompat = JobValidator::validate(
            &make_spec(VideoEncoderBackend::FfmpegNvenc),
            std::slice::from_ref(&graph),
            &tools,
            &incompatible_hw,
            &scratch,
        );
        let issue = rep_incompat
            .issues
            .iter()
            .find(|i| i.code == "FFMPEG_NVENC_DRIVER_INCOMPATIBLE")
            .expect("expected FFMPEG_NVENC_DRIVER_INCOMPATIBLE error");
        assert_eq!(issue.severity, IssueSeverity::Error);
        assert!(issue
            .suggested_fix
            .as_deref()
            .unwrap_or("")
            .contains("NVEncC64"));

        let compatible_hw = HardwareCapabilities {
            ffmpeg_nvenc_available: true,
            ffmpeg_nvenc_error: None,
            ..incompatible_hw.clone()
        };
        let rep_compat = JobValidator::validate(
            &make_spec(VideoEncoderBackend::FfmpegNvenc),
            std::slice::from_ref(&graph),
            &tools,
            &compatible_hw,
            &scratch,
        );
        assert!(!rep_compat
            .issues
            .iter()
            .any(|i| i.code == "FFMPEG_NVENC_DRIVER_INCOMPATIBLE"
                || i.code == "FFMPEG_NVENC_UNAVAILABLE"));

        let rep_nvencc = JobValidator::validate(
            &make_spec(VideoEncoderBackend::NvEncC),
            std::slice::from_ref(&graph),
            &tools,
            &incompatible_hw,
            &scratch,
        );
        assert!(!rep_nvencc
            .issues
            .iter()
            .any(|i| i.severity == IssueSeverity::Error));
    }

    #[test]
    fn validates_gpu_video_fps_modes_and_recalibration() {
        use nexusmuxer_protocol::{GpuDeviceInfo, GpuVendor, VideoCropMode, VideoRateControl};

        let scratch = std::env::temp_dir();
        let mut tools = HashMap::new();
        tools.insert(ToolKind::MkvMerge, PathBuf::from("mkvmerge.exe"));
        tools.insert(ToolKind::NvEncC, PathBuf::from("NVEncC64.exe"));
        tools.insert(ToolKind::Ffmpeg, PathBuf::from("ffmpeg.exe"));
        let hw = HardwareCapabilities {
            cuda_available: true,
            nvdec_available: true,
            nvenc_available: true,
            nvencc_available: true,
            gpus: vec![GpuDeviceInfo {
                device_id: 0,
                vendor: GpuVendor::Nvidia,
                name: "NVIDIA GeForce RTX 2060".into(),
                vram_mb: Some(6144),
                driver_version: Some("621.47".into()),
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
            }],
            ..Default::default()
        };

        let make_spec = |graph: &MediaGraph,
                         target_fps: Option<Rational>,
                         fps_mode: VideoFpsChangeMode,
                         hdr_mode: VideoHdrEncodeMode| JobSpec {
            job_id: "t_fps".into(),
            inputs: vec![graph.path.clone()],
            output: JobOutputMode::Mux {
                output_path: scratch.join("out_fps.mkv"),
                target_container: ContainerFormat::Matroska,
                title: None,
                keep_chapters: false,
                keep_attachments: false,
                external_chapters_input: None,
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
            },
            scratch_dir: Some(scratch.clone()),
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
                        hdr_mode,
                        crop: VideoCropMode::None,
                        resize: None,
                        target_fps,
                        fps_mode,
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
            ],
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        // 1. Unknown source FPS with ChangeDuration emits VIDEO_FPS_SOURCE_UNKNOWN error.
        let g_no_fps = sample_mkv_graph();
        let rep_unknown = JobValidator::validate(
            &make_spec(
                &g_no_fps,
                Some(Rational { num: 48, den: 1 }),
                VideoFpsChangeMode::ChangeDuration,
                VideoHdrEncodeMode::Sdr,
            ),
            std::slice::from_ref(&g_no_fps),
            &tools,
            &hw,
            &scratch,
        );
        assert!(rep_unknown
            .issues
            .iter()
            .any(|i| i.code == "VIDEO_FPS_SOURCE_UNKNOWN" && i.severity == IssueSeverity::Error));

        // 2. Invalid FPS emits VIDEO_FPS_INVALID error.
        let rep_invalid = JobValidator::validate(
            &make_spec(
                &g_no_fps,
                Some(Rational { num: 500, den: 1 }),
                VideoFpsChangeMode::KeepDuration,
                VideoHdrEncodeMode::Sdr,
            ),
            std::slice::from_ref(&g_no_fps),
            &tools,
            &hw,
            &scratch,
        );
        assert!(rep_invalid
            .issues
            .iter()
            .any(|i| i.code == "VIDEO_FPS_INVALID" && i.severity == IssueSeverity::Error));

        // 3. KeepDuration + PreserveDynamicHdr with DV video & differing FPS emits warning.
        let mut g_24 = sample_mkv_graph();
        if let TrackDetails::Video(ref mut v) = g_24.tracks[0].details {
            v.frame_rate = Some(Rational { num: 24, den: 1 });
        }
        let rep_keep_dv = JobValidator::validate(
            &make_spec(
                &g_24,
                Some(Rational { num: 48, den: 1 }),
                VideoFpsChangeMode::KeepDuration,
                VideoHdrEncodeMode::PreserveDynamicHdr,
            ),
            std::slice::from_ref(&g_24),
            &tools,
            &hw,
            &scratch,
        );
        assert!(rep_keep_dv.issues.iter().any(|i| {
            i.code == "VIDEO_FPS_KEEP_DURATION_DYNAMIC_HDR_MISMATCH"
                && i.severity == IssueSeverity::Warning
        }));

        // 4. ChangeDuration 24 -> 48 fps requires ffmpeg for copied audio and emits info summary.
        let mut tools_no_ff = tools.clone();
        tools_no_ff.remove(&ToolKind::Ffmpeg);
        let rep_change_no_ff = JobValidator::validate(
            &make_spec(
                &g_24,
                Some(Rational { num: 48, den: 1 }),
                VideoFpsChangeMode::ChangeDuration,
                VideoHdrEncodeMode::Sdr,
            ),
            std::slice::from_ref(&g_24),
            &tools_no_ff,
            &hw,
            &scratch,
        );
        assert!(rep_change_no_ff
            .issues
            .iter()
            .any(|i| i.code == "VIDEO_FPS_DURATION_RECALIBRATION"
                && i.severity == IssueSeverity::Info));
        assert!(rep_change_no_ff
            .issues
            .iter()
            .any(|i| i.code == "MISSING_TOOL" && i.message.contains("ffmpeg")));

        let rep_change_ok = JobValidator::validate(
            &make_spec(
                &g_24,
                Some(Rational { num: 48, den: 1 }),
                VideoFpsChangeMode::ChangeDuration,
                VideoHdrEncodeMode::Sdr,
            ),
            std::slice::from_ref(&g_24),
            &tools,
            &hw,
            &scratch,
        );
        assert!(!rep_change_ok
            .issues
            .iter()
            .any(|i| i.severity == IssueSeverity::Error));
    }

    #[test]
    fn mp4_dv_fast_remux_validates_active_and_fallback_modes() {
        let tools = all_tools();
        let hw = HardwareCapabilities::default();
        let scratch = std::env::temp_dir();

        // DV 8.1 MKV -> MP4 with FfmpegFastRemux: no MP4Box needed, 0 scratch, ACTIVE info.
        let mut g_dv81 = sample_mkv_graph();
        if let TrackDetails::Video(ref mut v) = g_dv81.tracks[0].details {
            v.hdr.dolby_vision = Some(DolbyVisionInfo {
                profile: DolbyVisionProfile::Profile8_1,
                codec_string: Some("dvhe.08.06".into()),
                enhancement_layer: None,
                has_rpu: true,
                bl_signal_compatibility_id: Some(1),
            });
        }
        let spec_dv81 = JobSpec {
            job_id: "j_val_dv81_fast".into(),
            inputs: vec![g_dv81.path.clone()],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\dv81.mp4"),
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
        let mut tools_no_mp4box = tools.clone();
        tools_no_mp4box.remove(&ToolKind::Mp4Box);
        let rep_dv81 = JobValidator::validate(
            &spec_dv81,
            std::slice::from_ref(&g_dv81),
            &tools_no_mp4box,
            &hw,
            &scratch,
        );
        assert!(rep_dv81.is_valid);
        assert_eq!(rep_dv81.estimated_peak_scratch_bytes, 0);
        assert!(rep_dv81
            .issues
            .iter()
            .any(|i| i.code == "MP4_DV_FAST_REMUX_ACTIVE" && i.severity == IssueSeverity::Info));

        // DV 7 MKV -> MP4 with FfmpegFastRemux: falls back to MP4Box and estimates scratch.
        let g_dv7 = sample_mkv_graph();
        let spec_dv7 = JobSpec {
            job_id: "j_val_dv7_fb".into(),
            inputs: vec![g_dv7.path.clone()],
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
        let rep_dv7 = JobValidator::validate(
            &spec_dv7,
            std::slice::from_ref(&g_dv7),
            &tools,
            &hw,
            &scratch,
        );
        assert!(rep_dv7
            .issues
            .iter()
            .any(|i| i.code == "MP4_DV_FAST_REMUX_FALLBACK" && i.severity == IssueSeverity::Info));
        assert!(rep_dv7.estimated_peak_scratch_bytes >= g_dv7.file_size_bytes);
    }

    #[test]
    fn validates_cpu_x264_x265_without_gpu_and_rejects_cpu_av1() {
        let g = sample_mkv_graph();
        let tools = all_tools();
        let hw = HardwareCapabilities::default();
        let scratch = std::env::temp_dir();

        let make_spec = |codec: TargetVideoCodec, bit_depth: u8, hdr_mode: VideoHdrEncodeMode| {
            JobSpec {
                job_id: "j_cpu_val".into(),
                inputs: vec![g.path.clone()],
                output: JobOutputMode::Mux {
                    output_path: scratch.join("cpu_out.mkv"),
                    target_container: ContainerFormat::Matroska,
                    title: None,
                    keep_chapters: false,
                    keep_attachments: false,
                    external_chapters_input: None,
                    mp4_faststart: false,
                    mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
                },
                scratch_dir: Some(scratch.clone()),
                track_ops: vec![TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                        backend: VideoEncoderBackend::FfmpegCpu,
                        codec,
                        gpu_device_id: None,
                        rate_control: nexusmuxer_protocol::VideoRateControl::ConstantQuality {
                            value: 18.0,
                        },
                        preset: Some("slow".into()),
                        bit_depth,
                        hdr_mode,
                        crop: nexusmuxer_protocol::VideoCropMode::None,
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
            }
        };

        let rep_hevc = JobValidator::validate(
            &make_spec(TargetVideoCodec::Hevc, 10, VideoHdrEncodeMode::PreserveDynamicHdr),
            std::slice::from_ref(&g),
            &tools,
            &hw,
            &scratch,
        );
        assert!(
            rep_hevc.is_valid,
            "CPU x265 should validate without any GPU: {:?}",
            rep_hevc.issues
        );

        let mut tools_no_dovi = tools.clone();
        tools_no_dovi.remove(&ToolKind::DoviTool);
        let rep_missing_dovi = JobValidator::validate(
            &make_spec(TargetVideoCodec::Hevc, 10, VideoHdrEncodeMode::PreserveDynamicHdr),
            std::slice::from_ref(&g),
            &tools_no_dovi,
            &hw,
            &scratch,
        );
        assert!(rep_missing_dovi
            .issues
            .iter()
            .any(|i| i.code == "MISSING_TOOL" && i.message.contains("dovi_tool")));

        let rep_av1 = JobValidator::validate(
            &make_spec(TargetVideoCodec::Av1, 10, VideoHdrEncodeMode::Sdr),
            std::slice::from_ref(&g),
            &tools,
            &hw,
            &scratch,
        );
        assert!(!rep_av1.is_valid);
        assert!(rep_av1
            .issues
            .iter()
            .any(|i| i.code == "CPU_AV1_UNSUPPORTED"));
    }

    #[test]
    fn validates_dynamic_video_quality_and_bitrate_bounds() {
        let scratch = std::env::temp_dir();
        let g = sample_mkv_graph();
        let mut tools = all_tools();
        tools.insert(ToolKind::QsvEncC, PathBuf::from("QSVEncC64.exe"));
        tools.insert(ToolKind::VceEncC, PathBuf::from("VCEEncC64.exe"));
        tools.insert(ToolKind::VsPipe, PathBuf::from("vspipe.exe"));
        tools.insert(ToolKind::FelBaker, PathBuf::from("felbaker.dll"));
        tools.insert(ToolKind::Ffms2, PathBuf::from("ffms2.dll"));

        let hw = HardwareCapabilities {
            nvenc_available: true,
            nvencc_available: true,
            ffmpeg_nvenc_available: true,
            qsv_available: true,
            qsvencc_available: true,
            amf_available: true,
            vceencc_available: true,
            gpus: vec![
                nexusmuxer_protocol::GpuDeviceInfo {
                    device_id: 0,
                    vendor: nexusmuxer_protocol::GpuVendor::Nvidia,
                    name: "Mock RTX".into(),
                    vram_mb: Some(16384),
                    driver_version: None,
                    is_integrated: false,
                    supports_hevc: true,
                    supports_hevc_10bit: true,
                    supports_h264: true,
                    supports_av1: true,
                    supports_hevc_decode: true,
                    supports_hevc_10bit_decode: true,
                    supports_h264_decode: true,
                    supports_av1_decode: true,
                    supports_vp9_decode: true,
                    supports_dynamic_hdr_encode: true,
                },
                nexusmuxer_protocol::GpuDeviceInfo {
                    device_id: 1,
                    vendor: nexusmuxer_protocol::GpuVendor::Intel,
                    name: "Mock Arc".into(),
                    vram_mb: Some(8192),
                    driver_version: None,
                    is_integrated: false,
                    supports_hevc: true,
                    supports_hevc_10bit: true,
                    supports_h264: true,
                    supports_av1: true,
                    supports_hevc_decode: true,
                    supports_hevc_10bit_decode: true,
                    supports_h264_decode: true,
                    supports_av1_decode: true,
                    supports_vp9_decode: true,
                    supports_dynamic_hdr_encode: true,
                },
                nexusmuxer_protocol::GpuDeviceInfo {
                    device_id: 0,
                    vendor: nexusmuxer_protocol::GpuVendor::Amd,
                    name: "Mock Radeon".into(),
                    vram_mb: Some(16384),
                    driver_version: None,
                    is_integrated: false,
                    supports_hevc: true,
                    supports_hevc_10bit: true,
                    supports_h264: true,
                    supports_av1: true,
                    supports_hevc_decode: true,
                    supports_hevc_10bit_decode: true,
                    supports_h264_decode: true,
                    supports_av1_decode: true,
                    supports_vp9_decode: true,
                    supports_dynamic_hdr_encode: true,
                },
            ],
            ..Default::default()
        };

        let validate_rc = |backend: VideoEncoderBackend,
                           codec: TargetVideoCodec,
                           rate_control: VideoRateControl| {
            let spec = JobSpec {
                job_id: "j_rc_val".into(),
                inputs: vec![g.path.clone()],
                output: JobOutputMode::Mux {
                    output_path: scratch.join("rc_out.mkv"),
                    target_container: ContainerFormat::Matroska,
                    title: None,
                    keep_chapters: false,
                    keep_attachments: false,
                    external_chapters_input: None,
                    mp4_faststart: false,
                    mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
                },
                scratch_dir: Some(scratch.clone()),
                track_ops: vec![TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::TranscodeVideo(VideoTranscodeSpec {
                        backend,
                        codec,
                        gpu_device_id: None,
                        rate_control,
                        preset: None,
                        bit_depth: 10,
                        hdr_mode: VideoHdrEncodeMode::Hdr10Only,
                        crop: nexusmuxer_protocol::VideoCropMode::None,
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
            JobValidator::validate(&spec, std::slice::from_ref(&g), &tools, &hw, &scratch)
        };

        // FfmpegCpu HEVC: 0 and 51 valid; 151, -1, NaN invalid
        assert!(validate_rc(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 0.0 }).is_valid);
        assert!(validate_rc(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 51.0 }).is_valid);
        for bad in [151.0, -1.0, f32::NAN] {
            let r = validate_rc(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: bad });
            assert!(!r.is_valid && r.issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"), "expected error for CPU {bad}: {:?}", r.issues);
        }

        // NVEncC & FFmpeg NVENC: HEVC 52 fails; AV1 63 passes, 64 fails
        for be in [VideoEncoderBackend::NvEncC, VideoEncoderBackend::FfmpegNvenc] {
            let r52 = validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 52.0 });
            assert!(r52.issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"));
            assert!(validate_rc(be, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 63.0 }).is_valid);
            let r64 = validate_rc(be, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 64.0 });
            assert!(r64.issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"));
        }

        // QSVEncC & FFmpeg QSV: 0 and 52 fail; 1 and 51 pass; 20.5 warns
        for be in [VideoEncoderBackend::QsvEncC, VideoEncoderBackend::FfmpegQsv] {
            assert!(validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 0.0 }).issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"));
            assert!(validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 52.0 }).issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"));
            assert!(validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 1.0 }).is_valid);
            assert!(validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 51.0 }).is_valid);
            let r_frac = validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 20.5 });
            assert!(r_frac.is_valid);
            assert!(r_frac.issues.iter().any(|i| i.code == "VIDEO_QUALITY_ROUNDED_TO_INT"));
        }

        // VCEEncC & FFmpeg AMF: HEVC 0/52 fail; AV1 100/255 pass, 256 fails
        for be in [VideoEncoderBackend::VceEncC, VideoEncoderBackend::FfmpegAmf] {
            assert!(validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 0.0 }).issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"));
            assert!(validate_rc(be, TargetVideoCodec::Hevc, VideoRateControl::ConstantQuality { value: 52.0 }).issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"));
            assert!(validate_rc(be, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 100.0 }).is_valid);
            assert!(validate_rc(be, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 255.0 }).is_valid);
            assert!(validate_rc(be, TargetVideoCodec::Av1, VideoRateControl::ConstantQuality { value: 256.0 }).issues.iter().any(|i| i.code == "INVALID_VIDEO_QUALITY"));
        }

        // AverageBitrate: 0 fails; 1 and 250000 pass
        let r_br0 = validate_rc(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 0 });
        assert!(!r_br0.is_valid && r_br0.issues.iter().any(|i| i.code == "INVALID_VIDEO_BITRATE"));
        assert!(validate_rc(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 1 }).is_valid);
        assert!(validate_rc(VideoEncoderBackend::FfmpegCpu, TargetVideoCodec::Hevc, VideoRateControl::AverageBitrate { kbps: 250_000 }).is_valid);

        // BakeDv7FelTo81: QsvEncC 0 fails; X265 0 passes; NvEncC 52 fails
        let validate_fel = |backend: FelBakeEncoderBackend, quality: f32| {
            let spec = JobSpec {
                job_id: "j_fel_q".into(),
                inputs: vec![g.path.clone()],
                output: JobOutputMode::Mux {
                    output_path: scratch.join("fel_q.mkv"),
                    target_container: ContainerFormat::Matroska,
                    title: None,
                    keep_chapters: false,
                    keep_attachments: false,
                    external_chapters_input: None,
                    mp4_faststart: false,
                    mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
                },
                scratch_dir: Some(scratch.clone()),
                track_ops: vec![TrackOperation {
                    source_input_index: 0,
                    source_track_index: 0,
                    action: TrackAction::ProcessHdr(HdrProcessingOp::BakeDv7FelTo81 {
                        backend,
                        gpu_device_id: None,
                        quality,
                        preset: None,
                        crop: nexusmuxer_protocol::VideoCropMode::None,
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
            JobValidator::validate(&spec, std::slice::from_ref(&g), &tools, &hw, &scratch)
        };
        assert!(validate_fel(FelBakeEncoderBackend::QsvEncC, 0.0).issues.iter().any(|i| i.code == "INVALID_FEL_QUALITY"));
        assert!(validate_fel(FelBakeEncoderBackend::X265, 0.0).is_valid);
        assert!(validate_fel(FelBakeEncoderBackend::NvEncC, 52.0).issues.iter().any(|i| i.code == "INVALID_FEL_QUALITY"));
    }

    #[test]
    fn validates_graphical_and_webm_subtitle_target_formats() {
        let fake_root = std::env::temp_dir().join(format!(
            "nexmux_val_ocr_test_{}",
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

        let g = sample_mkv_graph();
        let mut tools = all_tools();
        tools.insert(ToolKind::SubtitleEdit, se_exe);
        let hw = HardwareCapabilities::default();
        let scratch = std::env::temp_dir();

        let run_case = |output: JobOutputMode, target_format: TargetSubtitleFormat| {
            let spec = JobSpec {
                job_id: "sub_val_ut".into(),
                inputs: vec![g.path.clone()],
                output,
                scratch_dir: Some(scratch.clone()),
                track_ops: vec![TrackOperation {
                    source_input_index: 0,
                    source_track_index: 2,
                    action: TrackAction::OcrSubtitle(nexusmuxer_protocol::SubtitleOcrSpec {
                        target_format,
                        language: Some("eng".into()),
                        fix_common_errors: false,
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
                cleanup_policy: CleanupPolicy::AlwaysDelete,
                verify_output: false,
            };
            JobValidator::validate(&spec, std::slice::from_ref(&g), &tools, &hw, &scratch)
        };

        let mp4_out = JobOutputMode::Mux {
            output_path: PathBuf::from("out.mp4"),
            target_container: ContainerFormat::Mp4,
            title: None,
            keep_chapters: false,
            keep_attachments: false,
            external_chapters_input: None,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        assert!(run_case(mp4_out.clone(), TargetSubtitleFormat::Sup)
            .issues
            .iter()
            .any(|i| i.code == "MP4_GRAPHICAL_SUB_INCOMPATIBLE"));
        assert!(run_case(mp4_out, TargetSubtitleFormat::VobSub)
            .issues
            .iter()
            .any(|i| i.code == "MP4_GRAPHICAL_SUB_INCOMPATIBLE"));

        let webm_out = JobOutputMode::Mux {
            output_path: PathBuf::from("out.webm"),
            target_container: ContainerFormat::WebM,
            title: None,
            keep_chapters: false,
            keep_attachments: false,
            external_chapters_input: None,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        assert!(run_case(webm_out.clone(), TargetSubtitleFormat::Srt)
            .issues
            .iter()
            .any(|i| i.code == "WEBM_SUBTITLE_INCOMPATIBLE"));
        assert!(run_case(webm_out, TargetSubtitleFormat::WebVtt).is_valid);

        let ts_out = JobOutputMode::Mux {
            output_path: PathBuf::from("out.ts"),
            target_container: ContainerFormat::MpegTs,
            title: None,
            keep_chapters: false,
            keep_attachments: false,
            external_chapters_input: None,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        assert!(run_case(ts_out, TargetSubtitleFormat::VobSub)
            .issues
            .iter()
            .any(|i| i.code == "TS_VOBSUB_INCOMPATIBLE"));

        let mkv_out = JobOutputMode::Mux {
            output_path: PathBuf::from("out.mkv"),
            target_container: ContainerFormat::Matroska,
            title: None,
            keep_chapters: false,
            keep_attachments: false,
            external_chapters_input: None,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        assert!(run_case(mkv_out.clone(), TargetSubtitleFormat::Sup).is_valid);
        assert!(run_case(mkv_out, TargetSubtitleFormat::VobSub).is_valid);
    }
}
