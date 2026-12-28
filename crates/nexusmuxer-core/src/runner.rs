use crate::dag::{DagError, DagExecutor};
use crate::hardware::HardwareProber;
use crate::inspector::{InspectError, MediaGraphCache, MediaInspector};
use crate::planner::{JobPlanner, PlanError, PlannedJob, PlannerOptions};
use crate::scratch::{remove_dir_all_with_retry, resolve_unique_job_output, ScratchManager};
use crate::validator::JobValidator;
use nexusmuxer_adapters::crop;
use nexusmuxer_adapters::ffprobe::{self, FfprobeOutput};
use nexusmuxer_protocol::{
    AutoCropResult, ContainerFormat, DolbyVisionProfile, DvProcessingMode, HardwareCapabilities,
    Hdr10PlusProcessingMode, HdrProcessingOp, JobEvent, JobOutputMode, JobSpec, LogLevel,
    MediaGraph, ToolKind, TrackAction, TrackDetails, TrackKind, ValidationReport, VideoCropMode,
    VideoHdrEncodeMode,
};
use nexusmuxer_win32::ProcessPriority;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

#[derive(Debug, Error)]
pub enum JobRunError {
    #[error("Error inspecting inputs: {0}")]
    Inspect(#[from] InspectError),

    #[error("Pre-flight validation failed")]
    ValidationFailed(ValidationReport),

    #[error("DAG planning error: {0}")]
    Plan(#[from] PlanError),

    #[error("Scratch file preparation error: {0}")]
    PrepIo(#[from] std::io::Error),

    #[error("DAG execution error: {0}")]
    Dag(#[from] DagError),
}

/// Optional result of post-mux verification via MediaInspector on the generated file.
#[derive(Debug, Clone)]
pub struct PostMuxVerification {
    pub output_graph: MediaGraph,
    pub warnings: Vec<String>,
}

/// Pre-processed job context (all inspected inputs, detected hardware, and validation report).
#[derive(Debug, Clone)]
pub struct PreparedContext {
    pub graphs: Vec<MediaGraph>,
    pub hardware: HardwareCapabilities,
    pub validation: ValidationReport,
}

#[derive(Debug, Clone)]
pub struct ExecutionOutcome {
    pub planned: PlannedJob,
    pub verification: Option<PostMuxVerification>,
}

pub fn recommended_cpu_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(2, 4))
        .unwrap_or(2)
}

pub struct JobRunner {
    tool_paths: HashMap<ToolKind, PathBuf>,
    default_scratch_root: PathBuf,
    max_parallel_cpu: usize,
    max_parallel_gpu_override: Option<usize>,
    priority: ProcessPriority,
    enable_streaming_pipe: bool,
    cached_hardware: Option<HardwareCapabilities>,
    graph_cache: Option<Arc<MediaGraphCache>>,
}

impl JobRunner {
    pub fn new(tool_paths: HashMap<ToolKind, PathBuf>) -> Self {
        Self {
            tool_paths,
            default_scratch_root: std::env::temp_dir(),
            max_parallel_cpu: recommended_cpu_parallelism(),
            max_parallel_gpu_override: None,
            priority: ProcessPriority::BelowNormal,
            enable_streaming_pipe: true,
            cached_hardware: None,
            graph_cache: None,
        }
    }

    pub fn with_cached_hardware(mut self, hw: Option<HardwareCapabilities>) -> Self {
        self.cached_hardware = hw;
        self
    }

    pub fn with_graph_cache(mut self, cache: Arc<MediaGraphCache>) -> Self {
        self.graph_cache = Some(cache);
        self
    }

    pub fn with_scratch_root(mut self, root: PathBuf) -> Self {
        self.default_scratch_root = root;
        self
    }

    pub fn with_parallelism(mut self, cpu: usize, gpu: Option<usize>) -> Self {
        self.max_parallel_cpu = cpu.max(1);
        self.max_parallel_gpu_override = gpu;
        self
    }

    pub fn with_priority(mut self, priority: ProcessPriority) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_streaming_pipe(mut self, enabled: bool) -> Self {
        self.enable_streaming_pipe = enabled;
        self
    }

    /// Inspects all inputs in parallel, probes the GPU (if not cached), and validates `JobSpec`.
    pub async fn inspect_and_validate(&self, spec: &JobSpec) -> Result<PreparedContext, JobRunError> {
        let inspector = MediaInspector::new(self.tool_paths.clone());
        let cache_ref = self.graph_cache.as_deref();

        let (graphs, hardware) = if let Some(hw) = &self.cached_hardware {
            let graphs = inspector.inspect_many(&spec.inputs, cache_ref, 4).await?;
            (graphs, hw.clone())
        } else {
            let hw_prober = HardwareProber::new(self.tool_paths.clone());
            let (graphs_res, hardware) = tokio::join!(
                inspector.inspect_many(&spec.inputs, cache_ref, 4),
                hw_prober.probe()
            );
            (graphs_res?, hardware)
        };

        let validation = JobValidator::validate_with_options(
            spec,
            &graphs,
            &self.tool_paths,
            &hardware,
            &self.default_scratch_root,
            self.enable_streaming_pipe,
        );

        Ok(PreparedContext {
            graphs,
            hardware,
            validation,
        })
    }

    /// Builds the executable plan (`PlannedJob`), optionally running GPU hardware auto-crop
    /// on tracks that require it.
    pub async fn build_plan(
        &self,
        spec: &JobSpec,
        ctx: &PreparedContext,
        run_auto_crop: bool,
    ) -> Result<PlannedJob, JobRunError> {
        if !ctx.validation.is_valid {
            return Err(JobRunError::ValidationFailed(ctx.validation.clone()));
        }

        let detected_crops = if run_auto_crop {
            self.detect_needed_crops(spec, &ctx.graphs, &ctx.hardware)
                .await
        } else {
            HashMap::new()
        };

        let gpu_slots = self
            .max_parallel_gpu_override
            .unwrap_or(ctx.hardware.recommended_max_gpu_jobs)
            .max(1);

        let opts = PlannerOptions {
            default_scratch_root: self.default_scratch_root.clone(),
            max_parallel_cpu: self.max_parallel_cpu,
            max_parallel_gpu: gpu_slots,
            priority: self.priority,
            detected_crops,
            enable_streaming_pipe: self.enable_streaming_pipe,
            hardware: Some(ctx.hardware.clone()),
        };

        Ok(JobPlanner::plan(spec, &ctx.graphs, &self.tool_paths, &opts)?)
    }

    /// Complete end-to-end pipeline: inspect -> validate -> auto-crop -> plan -> write prep files
    /// -> execute DAG -> optional post-mux verification.
    pub async fn execute(
        &self,
        spec: &JobSpec,
        event_tx: mpsc::UnboundedSender<JobEvent>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<ExecutionOutcome, JobRunError> {
        let mut resolved_spec = spec.clone();
        if let Some((orig, resolved)) =
            resolve_unique_job_output(&mut resolved_spec.output, &HashSet::new())
        {
            info!(
                "Output path '{}' already exists; saving to '{}'",
                orig.display(),
                resolved.display()
            );
        }
        let ctx = self.inspect_and_validate(&resolved_spec).await?;
        self.execute_prepared(&resolved_spec, ctx, event_tx, cancel_rx)
            .await
    }

    /// Executes a job using an already-validated `PreparedContext` (avoids duplicate inspect/probe).
    pub async fn execute_prepared(
        &self,
        spec: &JobSpec,
        ctx: PreparedContext,
        event_tx: mpsc::UnboundedSender<JobEvent>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<ExecutionOutcome, JobRunError> {
        let mut resolved_spec = spec.clone();
        if let Some((orig, resolved)) =
            resolve_unique_job_output(&mut resolved_spec.output, &HashSet::new())
        {
            info!(
                "Output path '{}' already exists; saving to '{}'",
                orig.display(),
                resolved.display()
            );
        }
        let planned = self.build_plan(&resolved_spec, &ctx, true).await?;

        // Create scratch directory and helper files (.meta / dovi_tool JSON)
        let scratch = ScratchManager::new(&planned.dag.scratch_root, &planned.dag.job_id);
        let prep_res: std::io::Result<()> = async {
            tokio::fs::create_dir_all(scratch.workspace_dir()).await?;

            for pf in &planned.prep_files {
                if let Some(parent) = pf.path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::write(&pf.path, &pf.content).await?;
            }

            // In Demux mode, pre-create the destination directory
            if let JobOutputMode::Demux { output_dir, .. } = &resolved_spec.output {
                tokio::fs::create_dir_all(output_dir).await?;
            } else if let JobOutputMode::Bluray {
                output_path,
                as_iso: false,
            } = &resolved_spec.output
            {
                tokio::fs::create_dir_all(output_path).await?;
            }

            // Ensure staging subdirectories (e.g. ocr_op*, _attachments) exist before starting
            for node in &planned.dag.nodes {
                for (part, final_p) in &node.atomic_commits {
                    if let Some(parent) = part.parent() {
                        if !parent.as_os_str().is_empty() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                    }
                    if let Some(parent) = final_p.parent() {
                        if !parent.as_os_str().is_empty() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                    }
                }
                for out_p in &node.expected_outputs {
                    if let Some(parent) = out_p.parent() {
                        if !parent.as_os_str().is_empty() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                    }
                }
            }
            Ok(())
        }
        .await;

        if let Err(err) = prep_res {
            if planned.dag.cleanup_policy == nexusmuxer_protocol::CleanupPolicy::AlwaysDelete {
                let _ = remove_dir_all_with_retry(scratch.workspace_dir()).await;
            }
            return Err(JobRunError::PrepIo(err));
        }

        let mp4_decision =
            crate::planner::resolve_mp4_muxer_decision(&resolved_spec, &ctx.graphs);

        DagExecutor::execute(planned.dag.clone(), event_tx.clone(), cancel_rx).await?;

        let verification = if resolved_spec.verify_output
            || mp4_decision.ffmpeg_dv_fast_remux_active
        {
            if let JobOutputMode::Mux {
                output_path,
                target_container,
                ..
            } = &resolved_spec.output
            {
                let actual_output = planned
                    .dag
                    .final_output_path
                    .as_deref()
                    .unwrap_or(output_path.as_path());
                let ver = self
                    .verify_muxed_output(
                        &resolved_spec,
                        &ctx.graphs,
                        actual_output,
                        *target_container,
                        mp4_decision.ffmpeg_dv_fast_remux_active,
                    )
                    .await;
                if let Some(ref v) = ver {
                    if v.warnings.is_empty() {
                        let msg = if mp4_decision.ffmpeg_dv_fast_remux_active {
                            "Post-mux verification OK (FFmpeg Fast Remux): Dolby Vision box (dvcC/dvvC) and HDR metadata verified intact via ffprobe & MediaInfo."
                        } else {
                            "Post-mux verification OK (MediaInfo & ffprobe): output tracks and HDR metadata verified."
                        };
                        let _ = event_tx.send(JobEvent::LogLine {
                            job_id: planned.dag.job_id.clone(),
                            node_id: Some("post_mux_verify".into()),
                            level: LogLevel::Info,
                            message: msg.to_string(),
                        });
                    } else {
                        for w in &v.warnings {
                            let _ = event_tx.send(JobEvent::LogLine {
                                job_id: planned.dag.job_id.clone(),
                                node_id: Some("post_mux_verify".into()),
                                level: LogLevel::Warn,
                                message: w.clone(),
                            });
                        }
                    }
                }
                ver
            } else {
                None
            }
        } else {
            None
        };

        Ok(ExecutionOutcome {
            planned,
            verification,
        })
    }

    async fn detect_needed_crops(
        &self,
        spec: &JobSpec,
        graphs: &[MediaGraph],
        hardware: &HardwareCapabilities,
    ) -> HashMap<(usize, u32), AutoCropResult> {
        let mut results = HashMap::new();
        let Some(ffmpeg_bin) = self.tool_paths.get(&ToolKind::Ffmpeg) else {
            return results;
        };

        for op in &spec.track_ops {
            let needs_auto = match &op.action {
                TrackAction::TranscodeVideo(v) => {
                    matches!(v.crop, VideoCropMode::AutoCuda | VideoCropMode::AutoHw)
                }
                TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 {
                    crop_rpu: true,
                    explicit_crop: None,
                }) => true,
                TrackAction::ProcessHdr(HdrProcessingOp::BakeDv7FelTo81 { crop, .. }) => {
                    matches!(crop, VideoCropMode::AutoCuda | VideoCropMode::AutoHw)
                }
                TrackAction::ProcessHdr(HdrProcessingOp::InjectRpu {
                    crop_rpu: true,
                    explicit_crop: None,
                    ..
                }) => true,
                _ => false,
            };

            if !needs_auto {
                continue;
            }
            let key = (op.source_input_index, op.source_track_index);
            if results.contains_key(&key) {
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
            let TrackDetails::Video(v) = &track.details else {
                continue;
            };
            if v.width == 0 || v.height == 0 {
                continue;
            }

            let codec_str = format!("{} {}", track.codec_id, track.codec_name);
            let hwaccel = hardware.preferred_crop_hwaccel_for(Some(&codec_str), v.bit_depth);

            info!(
                "Starting {} auto-crop on {} (track #{}, {})",
                hwaccel.unwrap_or("CPU"),
                graph.path.display(),
                track.index,
                track.codec_name
            );

            match crop::detect_crop_for_stream(
                ffmpeg_bin,
                &graph.path,
                v.width,
                v.height,
                v.bit_depth,
                graph.duration_ms,
                hwaccel,
            )
            .await
            {
                Ok(res) => {
                    results.insert(key, res);
                }
                Err(e) => {
                    warn!("Auto-crop failed on {}: {e}", graph.path.display());
                }
            }
        }

        results
    }

    async fn verify_muxed_output(
        &self,
        spec: &JobSpec,
        input_graphs: &[MediaGraph],
        output_path: &Path,
        target_container: ContainerFormat,
        mp4_dv_fast_remux: bool,
    ) -> Option<PostMuxVerification> {
        let inspector = MediaInspector::new(self.tool_paths.clone());
        match inspector.inspect(output_path).await {
            Ok(out_graph) => {
                let expects_dv = expected_dv_profile_for_mux(spec, input_graphs).is_some()
                    || mp4_dv_fast_remux;
                let ffprobe_out = if matches!(
                    target_container,
                    ContainerFormat::Mp4 | ContainerFormat::Mov
                ) && expects_dv
                {
                    if let Some(ffprobe_bin) = self.tool_paths.get(&ToolKind::Ffprobe) {
                        match ffprobe::probe(ffprobe_bin, output_path).await {
                            Ok(ff) => Some(ff),
                            Err(e) => {
                                warn!(
                                    "Post-mux ffprobe verification failed on {}: {e}",
                                    output_path.display()
                                );
                                None
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                let warnings = evaluate_post_mux_verification(
                    spec,
                    input_graphs,
                    &out_graph,
                    target_container,
                    ffprobe_out.as_ref(),
                );

                Some(PostMuxVerification {
                    output_graph: out_graph,
                    warnings,
                })
            }
            Err(e) => {
                warn!("Post-mux verification failed on {}: {e}", output_path.display());
                None
            }
        }
    }
}

fn dv_profile_major_number(profile: DolbyVisionProfile) -> Option<u8> {
    match profile {
        DolbyVisionProfile::Profile4 => Some(4),
        DolbyVisionProfile::Profile5 => Some(5),
        DolbyVisionProfile::Profile7 => Some(7),
        DolbyVisionProfile::Profile8_1
        | DolbyVisionProfile::Profile8_2
        | DolbyVisionProfile::Profile8_4 => Some(8),
        DolbyVisionProfile::Other(n) => Some(n),
    }
}

/// Returns `Some(Some(profile))` when a specific DV profile is expected on the output video track,
/// `Some(None)` when DV is expected without a fixed profile constraint, or `None` when DV is not expected.
fn expected_dv_profile_for_mux(
    spec: &JobSpec,
    input_graphs: &[MediaGraph],
) -> Option<Option<DolbyVisionProfile>> {
    for op in &spec.track_ops {
        if matches!(op.action, TrackAction::Drop) {
            continue;
        }
        let Some(src_track) = input_graphs
            .get(op.source_input_index)
            .and_then(|g| g.tracks.iter().find(|t| t.index == op.source_track_index))
        else {
            continue;
        };
        if src_track.kind != TrackKind::Video {
            continue;
        }
        let src_dv = match &src_track.details {
            TrackDetails::Video(v) => v.hdr.dolby_vision.as_ref().map(|d| d.profile),
            _ => None,
        };
        match &op.action {
            TrackAction::Copy | TrackAction::ProcessHdr(HdrProcessingOp::StripHdr10Plus) => {
                if let Some(prof) = src_dv {
                    return Some(Some(prof));
                }
            }
            TrackAction::ProcessHdr(
                HdrProcessingOp::ConvertDv7To81 { .. }
                | HdrProcessingOp::BakeDv7FelTo81 { .. }
                | HdrProcessingOp::ConvertHdr10PlusToDv81,
            ) => return Some(Some(DolbyVisionProfile::Profile8_1)),
            TrackAction::ProcessHdr(HdrProcessingOp::InjectRpu { .. }) => return Some(None),
            TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
                dolby_vision,
                hdr10_plus,
            }) => {
                if matches!(hdr10_plus, Hdr10PlusProcessingMode::ConvertToDv81 { .. }) {
                    return Some(Some(DolbyVisionProfile::Profile8_1));
                }
                match dolby_vision {
                    DvProcessingMode::ConvertProfile { target_profile, .. } => {
                        let p = match target_profile {
                            nexusmuxer_protocol::DvConvertTargetProfile::Profile81Lossless
                            | nexusmuxer_protocol::DvConvertTargetProfile::Profile81PreserveMapping => {
                                DolbyVisionProfile::Profile8_1
                            }
                            nexusmuxer_protocol::DvConvertTargetProfile::Profile7Mel => {
                                DolbyVisionProfile::Profile7
                            }
                            nexusmuxer_protocol::DvConvertTargetProfile::Profile84Hlg => {
                                DolbyVisionProfile::Profile8_4
                            }
                        };
                        return Some(Some(p));
                    }
                    DvProcessingMode::BakeDv7FelTo81 { .. } => {
                        return Some(Some(DolbyVisionProfile::Profile8_1))
                    }
                    DvProcessingMode::InjectRpu { .. } | DvProcessingMode::MuxExternalEl { .. } => {
                        return Some(None)
                    }
                    DvProcessingMode::Strip => {}
                    DvProcessingMode::Keep => {
                        if let Some(prof) = src_dv {
                            return Some(Some(prof));
                        }
                    }
                }
            }
            TrackAction::TranscodeVideo(vspec)
                if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr =>
            {
                if src_dv.is_some() {
                    return Some(Some(DolbyVisionProfile::Profile8_1));
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn evaluate_post_mux_verification(
    spec: &JobSpec,
    input_graphs: &[MediaGraph],
    out_graph: &MediaGraph,
    target_container: ContainerFormat,
    ffprobe_out: Option<&FfprobeOutput>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if out_graph.file_size_bytes == 0 {
        warnings.push("Final output file is empty (0 bytes).".into());
    }

    let expected_active = spec
        .track_ops
        .iter()
        .filter(|op| {
            !matches!(
                op.action,
                TrackAction::Drop
                    | TrackAction::ProcessHdr(HdrProcessingOp::ExtractRpuOnly { .. })
            )
        })
        .count();

    let out_media_tracks = out_graph
        .tracks
        .iter()
        .filter(|t| t.kind != TrackKind::Chapters)
        .count();

    if out_graph.tracks.len() != expected_active && out_media_tracks != expected_active {
        warnings.push(format!(
            "Detected track count in final file ({}) differs from planned tracks ({expected_active}).",
            out_graph.tracks.len()
        ));
    }

    let out_vid = out_graph.tracks.iter().find_map(|t| match &t.details {
        TrackDetails::Video(v) => Some(v),
        _ => None,
    });

    for op in &spec.track_ops {
        if matches!(op.action, TrackAction::Drop) {
            continue;
        }
        let Some(v) = out_vid else {
            continue;
        };
        let src_vid = input_graphs
            .get(op.source_input_index)
            .and_then(|g| g.tracks.iter().find(|t| t.index == op.source_track_index))
            .and_then(|t| match &t.details {
                TrackDetails::Video(sv) => Some(sv),
                _ => None,
            });

        match &op.action {
            TrackAction::Copy => {
                if let Some(sv) = src_vid {
                    if let Some(src_dv) = &sv.hdr.dolby_vision {
                        match &v.hdr.dolby_vision {
                            None => warnings.push(
                                "Post-mux verification: Dolby Vision metadata not detected in final file."
                                    .into(),
                            ),
                            Some(out_dv) if out_dv.profile != src_dv.profile => warnings.push(
                                format!(
                                    "Post-mux verification: Dolby Vision profile changed from {:?} to {:?}.",
                                    src_dv.profile, out_dv.profile
                                ),
                            ),
                            Some(_) => {}
                        }
                    }
                    if sv.hdr.has_hdr10_plus && !v.hdr.has_hdr10_plus {
                        warnings.push(
                            "Post-mux verification: HDR10+ metadata not detected in final file."
                                .into(),
                        );
                    }
                    let out_has_hdr10_compat_dv = v.hdr.dolby_vision.as_ref().is_some_and(|dv| {
                        matches!(
                            dv.profile,
                            DolbyVisionProfile::Profile8_1 | DolbyVisionProfile::Profile7
                        ) || dv.bl_signal_compatibility_id == Some(1)
                    });
                    if sv.hdr.is_hdr10 && !v.hdr.is_hdr10 && !out_has_hdr10_compat_dv {
                        warnings.push(
                            "Post-mux verification: HDR10 static metadata not detected in final file."
                                .into(),
                        );
                    }
                    if sv.hdr.is_hlg && !v.hdr.is_hlg {
                        warnings.push(
                            "Post-mux verification: HLG metadata not detected in final file."
                                .into(),
                        );
                    }
                }
            }
            TrackAction::TranscodeVideo(vspec) => {
                if vspec.hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr {
                    if let Some(sv) = src_vid {
                        if sv.hdr.dolby_vision.is_some() && v.hdr.dolby_vision.is_none() {
                            warnings.push(
                                "Post-mux verification: Dolby Vision metadata not detected in final file."
                                    .into(),
                            );
                        }
                        if sv.hdr.has_hdr10_plus && !v.hdr.has_hdr10_plus {
                            warnings.push(
                                "Post-mux verification: HDR10+ metadata not detected in final file."
                                    .into(),
                            );
                        }
                    }
                }
            }
            TrackAction::ProcessHdr(hdr_op) => match hdr_op {
                HdrProcessingOp::ConvertDv7To81 { .. }
                | HdrProcessingOp::BakeDv7FelTo81 { .. }
                | HdrProcessingOp::ConvertHdr10PlusToDv81
                | HdrProcessingOp::InjectRpu { .. } => {
                    if v.hdr.dolby_vision.is_none() {
                        warnings.push(
                            "Post-mux verification: Dolby Vision metadata not detected in final file."
                                .into(),
                        );
                    }
                }
                HdrProcessingOp::StripDolbyVisionToHdr10 => {
                    if v.hdr.dolby_vision.is_some() {
                        warnings.push(
                            "Post-mux verification: final file still contains Dolby Vision metadata."
                                .into(),
                        );
                    }
                }
                HdrProcessingOp::Advanced {
                    dolby_vision,
                    hdr10_plus,
                } => {
                    let expects_dv = matches!(
                        hdr_op,
                        HdrProcessingOp::Advanced {
                            hdr10_plus: Hdr10PlusProcessingMode::ConvertToDv81 { .. },
                            ..
                        }
                    ) || matches!(
                        dolby_vision,
                        DvProcessingMode::ConvertProfile { .. }
                            | DvProcessingMode::BakeDv7FelTo81 { .. }
                            | DvProcessingMode::InjectRpu { .. }
                            | DvProcessingMode::MuxExternalEl { .. }
                    );
                    if expects_dv && v.hdr.dolby_vision.is_none() {
                        warnings.push(
                            "Post-mux verification: Dolby Vision metadata not detected in final file."
                                .into(),
                        );
                    }
                    if matches!(dolby_vision, DvProcessingMode::Strip)
                        && !matches!(
                            hdr10_plus,
                            Hdr10PlusProcessingMode::ConvertToDv81 { .. }
                        )
                        && v.hdr.dolby_vision.is_some()
                    {
                        warnings.push(
                            "Post-mux verification: final file still contains Dolby Vision metadata."
                                .into(),
                        );
                    }
                    let expects_no_h10p = matches!(
                        hdr10_plus,
                        Hdr10PlusProcessingMode::Strip
                            | Hdr10PlusProcessingMode::ConvertToDv81 {
                                drop_hdr10_plus_after: true,
                                ..
                            }
                    );
                    if expects_no_h10p && v.hdr.has_hdr10_plus {
                        warnings.push(
                            "Post-mux verification: final file still contains HDR10+ metadata."
                                .into(),
                        );
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    // MP4 container-level dvcC/dvvC box verification via ffprobe side_data_list
    if target_container == ContainerFormat::Mp4 {
        if let Some(expected_prof_opt) = expected_dv_profile_for_mux(spec, input_graphs) {
            if let Some(ff) = ffprobe_out {
                let vid_stream = ff
                    .streams
                    .iter()
                    .find(|s| s.codec_type.as_deref() == Some("video") && s.disposition.attached_pic != 1);
                match vid_stream {
                    None => warnings.push(
                        "Post-mux verification (ffprobe): MP4 video stream not found in final container."
                            .into(),
                    ),
                    Some(stream) => {
                        let dovi_sd = stream.side_data_list.iter().find(|sd| {
                            sd.get("side_data_type")
                                .and_then(|v| v.as_str())
                                .is_some_and(|t| t.to_ascii_lowercase().contains("dovi"))
                        });
                        match dovi_sd {
                            None => warnings.push(
                                "Post-mux verification (ffprobe): MP4 Dolby Vision configuration box (dvcC/dvvC) not detected in final container. Re-run using MP4Box (Max Compatibility) mode."
                                    .into(),
                            ),
                            Some(sd) => {
                                if let Some(exp_prof) = expected_prof_opt {
                                    let expected_major = dv_profile_major_number(exp_prof);
                                    let actual_major = sd
                                        .get("dv_profile")
                                        .and_then(|v| v.as_u64())
                                        .map(|n| n as u8);
                                    if let (Some(exp), Some(act)) = (expected_major, actual_major) {
                                        if exp != act {
                                            warnings.push(format!(
                                                "Post-mux verification (ffprobe): Dolby Vision profile mismatch in dvcC/dvvC box (expected {exp}, found {act})."
                                            ));
                                        }
                                    }
                                    if exp_prof == DolbyVisionProfile::Profile5 {
                                        let tag = stream
                                            .codec_tag_string
                                            .as_deref()
                                            .unwrap_or_default()
                                            .to_ascii_lowercase();
                                        if tag == "hvc1" || tag == "hev1" {
                                            warnings.push(format!(
                                                "Post-mux verification (ffprobe): Dolby Vision Profile 5 MP4 uses non-standard FourCC tag '{tag}' (expected 'dvh1')."
                                            ));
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

    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexusmuxer_adapters::ffprobe::{FfprobeDisposition, FfprobeStream};
    use nexusmuxer_protocol::{
        CleanupPolicy, DolbyVisionInfo, HdrInfo, Mp4DvMuxerMode, Rational, Track, TrackOperation,
        VideoTrackDetails,
    };

    fn make_graph(
        dv: Option<DolbyVisionProfile>,
        is_hdr10: bool,
        has_hdr10_plus: bool,
    ) -> MediaGraph {
        MediaGraph {
            path: PathBuf::from(r"D:\Video\test.mkv"),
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
                    frame_rate: Some(Rational { num: 24000, den: 1001 }),
                    bit_depth: Some(10),
                    color_primaries: Some("bt2020".into()),
                    transfer_characteristics: Some("smpte2084".into()),
                    matrix_coefficients: Some("bt2020nc".into()),
                    hdr: HdrInfo {
                        is_hdr10,
                        has_hdr10_plus,
                        dolby_vision: dv.map(|profile| DolbyVisionInfo {
                            profile,
                            codec_string: None,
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

    fn make_mp4_copy_spec() -> JobSpec {
        JobSpec {
            job_id: "j_verify".into(),
            inputs: vec![PathBuf::from(r"D:\Video\test.mkv")],
            output: JobOutputMode::Mux {
                output_path: PathBuf::from(r"D:\Video\test.mp4"),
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
            verify_output: true,
        }
    }

    fn make_ffprobe(tag: &str, dv_profile: Option<u64>) -> FfprobeOutput {
        let side_data_list = dv_profile
            .map(|p| {
                vec![serde_json::json!({
                    "side_data_type": "DOVI configuration record",
                    "dv_profile": p
                })]
            })
            .unwrap_or_default();
        FfprobeOutput {
            format: None,
            streams: vec![FfprobeStream {
                index: 0,
                codec_type: Some("video".into()),
                codec_tag_string: Some(tag.into()),
                disposition: FfprobeDisposition::default(),
                side_data_list,
                ..FfprobeStream::default()
            }],
            chapters: Vec::new(),
        }
    }

    #[test]
    fn post_mux_verify_passes_dv81_with_dvvc_box() {
        let src = make_graph(Some(DolbyVisionProfile::Profile8_1), true, false);
        let out = make_graph(Some(DolbyVisionProfile::Profile8_1), true, false);
        let ff = make_ffprobe("hvc1", Some(8));
        let warnings = evaluate_post_mux_verification(
            &make_mp4_copy_spec(),
            &[src],
            &out,
            ContainerFormat::Mp4,
            Some(&ff),
        );
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    }

    #[test]
    fn post_mux_verify_flags_missing_dvcc_dvvc_box_even_if_mediainfo_sees_dv() {
        let src = make_graph(Some(DolbyVisionProfile::Profile8_1), true, false);
        let out = make_graph(Some(DolbyVisionProfile::Profile8_1), true, false);
        let ff = make_ffprobe("hvc1", None);
        let warnings = evaluate_post_mux_verification(
            &make_mp4_copy_spec(),
            &[src],
            &out,
            ContainerFormat::Mp4,
            Some(&ff),
        );
        assert!(warnings.iter().any(|w| w.contains("dvcC/dvvC")));
    }

    #[test]
    fn post_mux_verify_checks_profile5_fourcc_tag() {
        let src = make_graph(Some(DolbyVisionProfile::Profile5), false, false);
        let out = make_graph(Some(DolbyVisionProfile::Profile5), false, false);

        let ff_wrong = make_ffprobe("hvc1", Some(5));
        let w_wrong = evaluate_post_mux_verification(
            &make_mp4_copy_spec(),
            std::slice::from_ref(&src),
            &out,
            ContainerFormat::Mp4,
            Some(&ff_wrong),
        );
        assert!(w_wrong.iter().any(|w| w.contains("dvh1")));

        let ff_ok = make_ffprobe("dvh1", Some(5));
        let w_ok = evaluate_post_mux_verification(
            &make_mp4_copy_spec(),
            &[src],
            &out,
            ContainerFormat::Mp4,
            Some(&ff_ok),
        );
        assert!(w_ok.is_empty(), "unexpected warnings: {w_ok:?}");
    }

    #[test]
    fn post_mux_verify_flags_hdr10_and_hdr10_plus_loss_on_copy() {
        let src = make_graph(None, true, true);
        let out = make_graph(None, false, false);
        let warnings = evaluate_post_mux_verification(
            &make_mp4_copy_spec(),
            &[src],
            &out,
            ContainerFormat::Mp4,
            None,
        );
        assert!(warnings.iter().any(|w| w.contains("HDR10+")));
        assert!(warnings.iter().any(|w| w.contains("HDR10 static")));
    }
}
