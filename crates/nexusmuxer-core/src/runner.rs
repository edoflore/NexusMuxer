use crate::dag::{DagError, DagExecutor};
use crate::hardware::HardwareProber;
use crate::inspector::{InspectError, MediaGraphCache, MediaInspector};
use crate::planner::{JobPlanner, PlanError, PlannedJob, PlannerOptions};
use crate::scratch::{resolve_unique_job_output, ScratchManager};
use crate::validator::JobValidator;
use nexusmuxer_adapters::crop;
use nexusmuxer_protocol::{
    AutoCropResult, HardwareCapabilities, HdrProcessingOp, JobEvent, JobOutputMode, JobSpec,
    MediaGraph, ToolKind, TrackAction, TrackDetails, TrackKind, ValidationReport, VideoCropMode,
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

        DagExecutor::execute(planned.dag.clone(), event_tx, cancel_rx).await?;

        let verification = if resolved_spec.verify_output {
            if let JobOutputMode::Mux { output_path, .. } = &resolved_spec.output {
                self.verify_muxed_output(&resolved_spec, output_path).await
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
        output_path: &Path,
    ) -> Option<PostMuxVerification> {
        let inspector = MediaInspector::new(self.tool_paths.clone());
        match inspector.inspect(output_path).await {
            Ok(out_graph) => {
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

                if out_graph.tracks.len() != expected_active
                    && out_media_tracks != expected_active
                {
                    warnings.push(format!(
                        "Detected track count in final file ({}) differs from planned tracks ({expected_active}).",
                        out_graph.tracks.len()
                    ));
                }

                // Specific check for Dolby Vision 8.1 or HDR10 stripping
                for op in &spec.track_ops {
                    if let TrackAction::ProcessHdr(hdr_op) = &op.action {
                        let out_vid = out_graph.tracks.iter().find_map(|t| match &t.details {
                            TrackDetails::Video(v) => Some(v),
                            _ => None,
                        });
                        if let Some(v) = out_vid {
                            match hdr_op {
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
                                    use nexusmuxer_protocol::{
                                        DvProcessingMode, Hdr10PlusProcessingMode,
                                    };
                                    let expects_dv = matches!(
                                        hdr10_plus,
                                        Hdr10PlusProcessingMode::ConvertToDv81 { .. }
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
                            }
                        }
                    }
                }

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
