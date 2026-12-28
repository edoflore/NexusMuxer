use crate::batch::{BatchError, BatchScanner};
use crate::inspector::{MediaGraphCache, MediaInspector};
use crate::presets::{CustomPresetStore, PresetApplyOptions, RuleEngine};
use crate::runner::{JobRunError, JobRunner};
use crate::scratch::{
    normalize_path_key, resolve_unique_job_output, ScratchManager,
};
use nexusmuxer_protocol::{
    BatchSkippedFile, BatchSubmitResult, HardwareCapabilities, JobEvent, JobOutputMode,
    JobQueueStatus, JobSpec, JobSummary, JobTerminalStatus, ToolKind, ValidationReport,
};
use nexusmuxer_win32::ProcessPriority;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, watch, RwLock, Semaphore};
use tracing::{error, info, warn};

const HISTORY_FILENAME: &str = "jobs_history.json";
const MAX_HISTORY_ITEMS: usize = 100;

struct ManagedJob {
    summary: JobSummary,
    node_percents: HashMap<String, f32>,
    active_node_etas: HashMap<String, u64>,
    completed_node_ids: HashSet<String>,
    started_at: Option<Instant>,
    cancel_tx: watch::Sender<bool>,
    force_start_tx: watch::Sender<bool>,
}

struct PendingOutputReservation {
    set: Arc<std::sync::Mutex<HashSet<String>>>,
    key: String,
}

impl PendingOutputReservation {
    fn new(set: Arc<std::sync::Mutex<HashSet<String>>>, key: String) -> Self {
        Self { set, key }
    }
}

impl Drop for PendingOutputReservation {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            guard.remove(&self.key);
        }
    }
}

/// Persistent daemon job queue manager: orchestrates background jobs, caps concurrent jobs
/// to prevent disk I/O saturation, supports immediate cancellation via Win32 Job Objects,
/// and broadcasts all `JobEvent` updates to connected GUI clients.
pub struct JobManager {
    tool_paths: Arc<RwLock<HashMap<ToolKind, PathBuf>>>,
    graph_cache: Arc<MediaGraphCache>,
    hardware_cache: Arc<RwLock<Option<HardwareCapabilities>>>,
    default_scratch_root: PathBuf,
    default_max_parallel_cpu: usize,
    default_max_parallel_gpu: Option<usize>,
    priority: ProcessPriority,
    history_path: Option<PathBuf>,
    jobs: Arc<RwLock<HashMap<String, ManagedJob>>>,
    pending_outputs: Arc<std::sync::Mutex<HashSet<String>>>,
    concurrency_gate: Arc<Semaphore>,
    event_tx: broadcast::Sender<JobEvent>,
}

impl JobManager {
    pub fn new(
        tool_paths: HashMap<ToolKind, PathBuf>,
        default_scratch_root: PathBuf,
        default_max_parallel_cpu: usize,
        default_max_parallel_gpu: Option<usize>,
        max_concurrent_jobs: usize,
    ) -> Self {
        let (event_tx, _) = broadcast::channel(1024);
        let history_path = nexusmuxer_win32::default_data_dir().map(|d| d.join(HISTORY_FILENAME));

        let mut initial_jobs = HashMap::new();
        if let Some(ref hp) = history_path {
            if let Ok(raw) = std::fs::read_to_string(hp) {
                if let Ok(list) = serde_json::from_str::<Vec<JobSummary>>(&raw) {
                    for mut s in list {
                        // Any jobs left in Running/Queued state from a previous crash
                        if matches!(s.status, JobQueueStatus::Running | JobQueueStatus::Queued) {
                            s.status = JobQueueStatus::Failed;
                            s.error = Some("Interrupted by unexpected daemon shutdown".into());
                        }
                        let (cancel_tx, _) = watch::channel(true);
                        let (force_start_tx, _) = watch::channel(false);
                        initial_jobs.insert(
                            s.job_id.clone(),
                            ManagedJob {
                                summary: s,
                                node_percents: HashMap::new(),
                                active_node_etas: HashMap::new(),
                                completed_node_ids: HashSet::new(),
                                started_at: None,
                                cancel_tx,
                                force_start_tx,
                            },
                        );
                    }
                }
            }
        }

        Self {
            tool_paths: Arc::new(RwLock::new(tool_paths)),
            graph_cache: Arc::new(MediaGraphCache::new()),
            hardware_cache: Arc::new(RwLock::new(None)),
            default_scratch_root,
            default_max_parallel_cpu: default_max_parallel_cpu.max(1),
            default_max_parallel_gpu,
            priority: ProcessPriority::BelowNormal,
            history_path,
            jobs: Arc::new(RwLock::new(initial_jobs)),
            pending_outputs: Arc::new(std::sync::Mutex::new(HashSet::new())),
            concurrency_gate: Arc::new(Semaphore::new(max_concurrent_jobs.max(1))),
            event_tx,
        }
    }

    pub fn with_shared_caches(
        mut self,
        tool_paths: Arc<RwLock<HashMap<ToolKind, PathBuf>>>,
        graph_cache: Arc<MediaGraphCache>,
        hardware_cache: Arc<RwLock<Option<HardwareCapabilities>>>,
    ) -> Self {
        self.tool_paths = tool_paths;
        self.graph_cache = graph_cache;
        self.hardware_cache = hardware_cache;
        self
    }

    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.event_tx.subscribe()
    }

    /// Returns normalized output paths reserved by currently queued, running, or in-flight submitted jobs.
    pub async fn active_output_paths(&self) -> HashSet<String> {
        let jobs_guard = self.jobs.read().await;
        let pending_guard = self
            .pending_outputs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut set = HashSet::new();
        for m in jobs_guard.values() {
            if matches!(m.summary.status, JobQueueStatus::Queued | JobQueueStatus::Running) {
                if let Some(ref p) = m.summary.output_path {
                    set.insert(normalize_path_key(p));
                }
            }
        }
        set.extend(pending_guard.iter().cloned());
        set
    }

    pub async fn get_status(&self, job_id: &str) -> Option<JobSummary> {
        let guard = self.jobs.read().await;
        guard.get(job_id).map(|m| m.summary.clone())
    }

    pub async fn list_jobs(&self) -> Vec<JobSummary> {
        let guard = self.jobs.read().await;
        let mut list: Vec<JobSummary> = guard.values().map(|m| m.summary.clone()).collect();
        list.sort_by(|a, b| b.created_at_unix_ms.cmp(&a.created_at_unix_ms));
        list
    }

    /// Forces immediate execution of a currently `Queued` job, running it in parallel.
    pub async fn force_start_job(&self, job_id: &str) -> bool {
        let guard = self.jobs.read().await;
        let Some(entry) = guard.get(job_id) else {
            return false;
        };
        if entry.summary.status != JobQueueStatus::Queued {
            return false;
        }
        let _ = entry.force_start_tx.send(true);
        true
    }

    /// Cancels a queued or running job. If running, the `watch` channel triggers
    /// cancellation in `DagExecutor`, closing the Win32 Job Object to terminate child processes.
    pub async fn cancel_job(&self, job_id: &str) -> bool {
        let mut guard = self.jobs.write().await;
        let Some(entry) = guard.get_mut(job_id) else {
            return false;
        };
        if matches!(
            entry.summary.status,
            JobQueueStatus::Succeeded | JobQueueStatus::Failed | JobQueueStatus::Cancelled
        ) {
            return false;
        }
        let _ = entry.cancel_tx.send(true);
        if entry.summary.status == JobQueueStatus::Queued {
            entry.summary.status = JobQueueStatus::Cancelled;
            entry.summary.finished_at_unix_ms = Some(now_unix_ms());
            entry.summary.error = Some("Cancelled while queued".into());
        }
        true
    }

    /// Removes all finished jobs (`Succeeded`, `Failed`, `Cancelled`) from the queue and
    /// persistent history (`jobs_history.json`), preserving `Queued` and `Running` jobs.
    pub async fn clear_finished_jobs(&self) -> usize {
        let removed = {
            let mut guard = self.jobs.write().await;
            let before = guard.len();
            guard.retain(|_, entry| {
                matches!(
                    entry.summary.status,
                    JobQueueStatus::Queued | JobQueueStatus::Running
                )
            });
            before.saturating_sub(guard.len())
        };
        if removed > 0 {
            persist_history(&self.jobs, self.history_path.as_deref()).await;
        }
        removed
    }

    /// Validates `JobSpec` immediately (failing fast on pre-flight errors) and enqueues
    /// asynchronous background execution, returning the initial `JobSummary`.
    /// If `start_immediately` is true, bypasses the queue semaphore and starts the job in parallel immediately.
    pub async fn submit_job(
        &self,
        mut spec: JobSpec,
        max_parallel_cpu: Option<usize>,
        max_parallel_gpu: Option<usize>,
        enable_streaming_pipe: Option<bool>,
        start_immediately: bool,
    ) -> Result<JobSummary, SubmitJobError> {
        if spec.job_id.trim().is_empty() {
            spec.job_id = ScratchManager::generate_job_id();
        }
        let job_id = spec.job_id.clone();

        // Reserve a collision-free output path before pre-flight inspection awaits I/O.
        let pending_guard = {
            let jobs_guard = self.jobs.read().await;
            let mut pending_guard = self
                .pending_outputs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut reserved = HashSet::new();
            for m in jobs_guard.values() {
                if matches!(m.summary.status, JobQueueStatus::Queued | JobQueueStatus::Running) {
                    if let Some(ref p) = m.summary.output_path {
                        reserved.insert(normalize_path_key(p));
                    }
                }
            }
            reserved.extend(pending_guard.iter().cloned());
            if let Some((orig, resolved)) = resolve_unique_job_output(&mut spec.output, &reserved) {
                info!(
                    "Output path '{}' already exists or is reserved; job '{}' will write to '{}'",
                    orig.display(),
                    job_id,
                    resolved.display()
                );
            }
            match &spec.output {
                JobOutputMode::Mux { output_path, .. }
                | JobOutputMode::Bluray { output_path, .. } => {
                    let key = normalize_path_key(output_path);
                    pending_guard.insert(key.clone());
                    Some(PendingOutputReservation::new(
                        Arc::clone(&self.pending_outputs),
                        key,
                    ))
                }
                JobOutputMode::Demux { .. } | JobOutputMode::PatchMkvInPlace { .. } => None,
            }
        };

        let cpu_slots = max_parallel_cpu
            .unwrap_or(self.default_max_parallel_cpu)
            .max(1);
        let gpu_slots = max_parallel_gpu.or(self.default_max_parallel_gpu);

        let paths = self.tool_paths.read().await.clone();
        let cached_hw = self.hardware_cache.read().await.clone();
        let had_hw_cache = cached_hw.is_some();

        let runner = JobRunner::new(paths)
            .with_scratch_root(self.default_scratch_root.clone())
            .with_parallelism(cpu_slots, gpu_slots)
            .with_priority(self.priority)
            .with_streaming_pipe(enable_streaming_pipe.unwrap_or(true))
            .with_graph_cache(Arc::clone(&self.graph_cache))
            .with_cached_hardware(cached_hw);

        // Immediate pre-flight check before accepting the job into the queue
        let ctx = runner
            .inspect_and_validate(&spec)
            .await
            .map_err(SubmitJobError::Run)?;
        if !had_hw_cache {
            *self.hardware_cache.write().await = Some(ctx.hardware.clone());
        }
        if !ctx.validation.is_valid {
            return Err(SubmitJobError::ValidationFailed(ctx.validation));
        }

        let output_path = match &spec.output {
            JobOutputMode::Mux { output_path, .. } => Some(output_path.clone()),
            JobOutputMode::Bluray { output_path, .. } => Some(output_path.clone()),
            JobOutputMode::Demux { output_dir, .. } => Some(output_dir.clone()),
            JobOutputMode::PatchMkvInPlace { target_path, .. } => Some(target_path.clone()),
        };

        let display_name = compute_job_display_name(&spec);

        let summary = JobSummary {
            job_id: job_id.clone(),
            display_name,
            status: JobQueueStatus::Queued,
            total_nodes: 0,
            completed_nodes: 0,
            progress_percent: 0.0,
            current_node: None,
            output_path,
            error: None,
            created_at_unix_ms: now_unix_ms(),
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
            elapsed_ms: None,
            eta_seconds: None,
            throughput_mb_s: None,
            active_node_percent: None,
            telemetry: None,
        };

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (force_start_tx, mut force_start_rx) = watch::channel(start_immediately);
        let mut wait_cancel_rx = cancel_rx.clone();
        {
            let mut guard = self.jobs.write().await;
            guard.insert(
                job_id.clone(),
                ManagedJob {
                    summary: summary.clone(),
                    node_percents: HashMap::new(),
                    active_node_etas: HashMap::new(),
                    completed_node_ids: HashSet::new(),
                    started_at: None,
                    cancel_tx,
                    force_start_tx,
                },
            );
        }
        drop(pending_guard);

        let jobs_map = Arc::clone(&self.jobs);
        let pending_outputs_map = Arc::clone(&self.pending_outputs);
        let gate = Arc::clone(&self.concurrency_gate);
        let broadcast_tx = self.event_tx.clone();
        let history_path = self.history_path.clone();

        tokio::spawn(async move {
            let permit = if start_immediately {
                gate.try_acquire_owned().ok()
            } else {
                tokio::select! {
                    biased;
                    _ = wait_until_true(&mut wait_cancel_rx) => {
                        persist_history(&jobs_map, history_path.as_deref()).await;
                        return;
                    }
                    _ = wait_until_true(&mut force_start_rx) => {
                        gate.try_acquire_owned().ok()
                    }
                    res = Arc::clone(&gate).acquire_owned() => {
                        match res {
                            Ok(p) => Some(p),
                            Err(_) => return,
                        }
                    }
                }
            };

            if *cancel_rx.borrow() {
                drop(permit);
                persist_history(&jobs_map, history_path.as_deref()).await;
                return;
            }

            let renamed_before_start = {
                let jobs_guard = jobs_map.read().await;
                let pending_guard = pending_outputs_map
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let mut other_active = HashSet::new();
                for (id, m) in jobs_guard.iter() {
                    if id != &job_id
                        && matches!(m.summary.status, JobQueueStatus::Queued | JobQueueStatus::Running)
                    {
                        if let Some(ref p) = m.summary.output_path {
                            other_active.insert(normalize_path_key(p));
                        }
                    }
                }
                other_active.extend(pending_guard.iter().cloned());
                resolve_unique_job_output(&mut spec.output, &other_active)
            };

            {
                let mut guard = jobs_map.write().await;
                if let Some(m) = guard.get_mut(&job_id) {
                    if let Some((orig, resolved)) = renamed_before_start {
                        info!(
                            "Output path '{}' became occupied while queued; job '{}' will write to '{}'",
                            orig.display(),
                            job_id,
                            resolved.display()
                        );
                        m.summary.output_path = Some(resolved);
                    }
                    m.summary.status = JobQueueStatus::Running;
                    m.started_at = Some(Instant::now());
                    if m.summary.started_at_unix_ms.is_none() {
                        m.summary.started_at_unix_ms = Some(now_unix_ms());
                    }
                }
            }

            let (local_tx, mut local_rx) = mpsc::unbounded_channel::<JobEvent>();

            // Bridge task: updates JobSummary and broadcasts events to GUI clients
            let bridge_jobs = Arc::clone(&jobs_map);
            let bridge_bcast = broadcast_tx.clone();
            let bridge_job_id = job_id.clone();
            let bridge_task = tokio::spawn(async move {
                while let Some(ev) = local_rx.recv().await {
                    update_summary_from_event(&bridge_jobs, &bridge_job_id, &ev).await;
                    let _ = bridge_bcast.send(ev);
                }
            });

            info!("Starting queued job '{job_id}'");
            let exec_res = runner.execute_prepared(&spec, ctx, local_tx, cancel_rx).await;
            let _ = bridge_task.await;
            drop(permit);

            // If runner.execute failed before launching DagExecutor (e.g. prep_files I/O error),
            // ensure the terminal status and JobFinished event are still emitted.
            if let Err(err) = exec_res {
                let mut emit_fallback_finished = false;
                {
                    let mut guard = jobs_map.write().await;
                    if let Some(m) = guard.get_mut(&job_id) {
                        if matches!(m.summary.status, JobQueueStatus::Queued | JobQueueStatus::Running)
                        {
                            let finished_ms = now_unix_ms();
                            m.summary.status = JobQueueStatus::Failed;
                            m.summary.error = Some(err.to_string());
                            m.summary.finished_at_unix_ms = Some(finished_ms);
                            if let Some(st) = m.started_at {
                                m.summary.elapsed_ms = Some(st.elapsed().as_millis() as u64);
                            } else if let Some(st_unix) = m.summary.started_at_unix_ms {
                                m.summary.elapsed_ms = Some(finished_ms.saturating_sub(st_unix));
                            }
                            emit_fallback_finished = true;
                        }
                    }
                }
                if emit_fallback_finished {
                    error!("Job '{job_id}' failed to start: {err}");
                    let _ = broadcast_tx.send(JobEvent::JobFinished {
                        job_id: job_id.clone(),
                        status: JobTerminalStatus::Failed,
                        output_path: None,
                        elapsed_ms: 0,
                        error: Some(err.to_string()),
                    });
                }
            }

            persist_history(&jobs_map, history_path.as_deref()).await;
        });

        Ok(summary)
    }

    /// Scans a directory, applies the Smart Preset (built-in or custom) to each file,
    /// and sequentially enqueues all valid jobs into the managed queue.
    #[allow(clippy::too_many_arguments)]
    pub async fn submit_batch(
        &self,
        input_dir: &std::path::Path,
        output_dir: &std::path::Path,
        preset_id: &str,
        recursive: bool,
        extensions: Option<&[String]>,
        preferred_languages: Vec<String>,
        scratch_dir: Option<PathBuf>,
        cleanup_policy: Option<nexusmuxer_protocol::CleanupPolicy>,
        max_parallel_cpu: Option<usize>,
        max_parallel_gpu: Option<usize>,
        enable_streaming_pipe: Option<bool>,
        auto_name_tracks: Option<nexusmuxer_protocol::TrackAutoNamerConfig>,
        normalize_bcp47: bool,
        custom_store: &CustomPresetStore,
    ) -> Result<BatchSubmitResult, BatchError> {
        let scan = BatchScanner::scan(
            input_dir,
            output_dir,
            preset_id,
            recursive,
            extensions,
            custom_store,
        )?;

        let paths = self.tool_paths.read().await.clone();
        let (preferred_gpu_backend, hardware_opt) = if RuleEngine::find_preset_info(
            preset_id,
            custom_store,
        )
        .is_some_and(|p| p.requires_gpu)
        {
            let hw = if let Some(cached) = self.hardware_cache.read().await.clone() {
                cached
            } else {
                let probed = crate::hardware::HardwareProber::new(paths.clone())
                    .probe()
                    .await;
                *self.hardware_cache.write().await = Some(probed.clone());
                probed
            };
            (hw.preferred_encoder_backend(), Some(hw))
        } else {
            (None, None)
        };
        let inspector = MediaInspector::new(paths);
        let mut submitted_jobs = Vec::new();
        let mut skipped_files = Vec::new();

        for item in scan.items {
            let graph = match inspector.inspect_cached(&item.input_path, &self.graph_cache).await {
                Ok(g) => g,
                Err(e) => {
                    skipped_files.push(BatchSkippedFile {
                        input_path: item.input_path,
                        reason: format!("Probe error: {e}"),
                    });
                    continue;
                }
            };

            let mut applied = match RuleEngine::apply_preset_with_store(
                preset_id,
                std::slice::from_ref(&graph),
                &PresetApplyOptions {
                    output_path: item.suggested_output_path,
                    preferred_languages: preferred_languages.clone(),
                    scratch_dir: scratch_dir.clone(),
                    cleanup_policy,
                    preferred_gpu_backend,
                    hardware: hardware_opt.clone(),
                },
                custom_store,
            ) {
                Ok(a) => a,
                Err(e) => {
                    skipped_files.push(BatchSkippedFile {
                        input_path: item.input_path,
                        reason: format!("Preset error: {e}"),
                    });
                    continue;
                }
            };

            if auto_name_tracks.is_some() || normalize_bcp47 {
                crate::autonamer::apply_autonamer_to_job_spec(
                    &mut applied.job_spec,
                    std::slice::from_ref(&graph),
                    auto_name_tracks.as_ref(),
                    normalize_bcp47,
                );
            }

            match self
                .submit_job(
                    applied.job_spec,
                    max_parallel_cpu,
                    max_parallel_gpu,
                    enable_streaming_pipe,
                    false,
                )
                .await
            {
                Ok(summary) => submitted_jobs.push(summary),
                Err(SubmitJobError::ValidationFailed(rep)) => {
                    let msg = rep
                        .issues
                        .iter()
                        .map(|i| format!("[{}] {}", i.code, i.message))
                        .collect::<Vec<_>>()
                        .join("; ");
                    skipped_files.push(BatchSkippedFile {
                        input_path: item.input_path,
                        reason: format!("Validation failed: {msg}"),
                    });
                }
                Err(SubmitJobError::Run(e)) => {
                    skipped_files.push(BatchSkippedFile {
                        input_path: item.input_path,
                        reason: format!("Job startup error: {e}"),
                    });
                }
            }
        }

        Ok(BatchSubmitResult {
            preset_id: preset_id.to_string(),
            submitted_jobs,
            skipped_files,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SubmitJobError {
    #[error("Pre-flight validation failed")]
    ValidationFailed(ValidationReport),

    #[error("{0}")]
    Run(#[from] JobRunError),
}

async fn update_summary_from_event(
    jobs: &Arc<RwLock<HashMap<String, ManagedJob>>>,
    job_id: &str,
    ev: &JobEvent,
) {
    let mut guard = jobs.write().await;
    let Some(entry) = guard.get_mut(job_id) else {
        return;
    };

    match ev {
        JobEvent::JobStarted { total_nodes, .. } => {
            entry.summary.status = JobQueueStatus::Running;
            entry.summary.total_nodes = *total_nodes;
            entry.summary.completed_nodes = 0;
            entry.summary.progress_percent = 0.0;
            entry.summary.eta_seconds = None;
            entry.summary.throughput_mb_s = None;
            entry.summary.active_node_percent = Some(0.0);
            entry.summary.telemetry = None;
            entry.node_percents.clear();
            entry.active_node_etas.clear();
            entry.completed_node_ids.clear();
            if entry.started_at.is_none() {
                entry.started_at = Some(Instant::now());
            }
            if entry.summary.started_at_unix_ms.is_none() {
                entry.summary.started_at_unix_ms = Some(now_unix_ms());
            }
            entry.summary.elapsed_ms = None;
        }
        JobEvent::NodeStarted { node_id, label, .. } => {
            entry.summary.current_node = Some(label.clone());
            entry.summary.active_node_percent = Some(0.0);
            entry.summary.telemetry = None;
            entry.node_percents.entry(node_id.clone()).or_insert(0.0);
        }
        JobEvent::NodeProgress {
            node_id,
            percent,
            throughput_mb_s,
            eta_seconds,
            telemetry,
            ..
        } => {
            if !entry.completed_node_ids.contains(node_id) {
                let clamped = percent.clamp(0.0, 100.0);
                let slot = entry.node_percents.entry(node_id.clone()).or_insert(0.0);
                *slot = (*slot).max(clamped);
                entry.summary.active_node_percent = Some(clamped);
                if let Some(eta) = eta_seconds {
                    entry.active_node_etas.insert(node_id.clone(), *eta);
                }
                if throughput_mb_s.is_some() {
                    entry.summary.throughput_mb_s = *throughput_mb_s;
                }
                if telemetry.is_some() {
                    entry.summary.telemetry = telemetry.clone();
                }
                recompute_overall_progress(entry);
            }
        }
        JobEvent::NodeCompleted { node_id, .. } => {
            if entry.completed_node_ids.insert(node_id.clone()) {
                entry.node_percents.insert(node_id.clone(), 100.0);
                entry.active_node_etas.remove(node_id);
                entry.summary.completed_nodes = entry.completed_node_ids.len();
                recompute_overall_progress(entry);
            }
        }
        JobEvent::JobFinished {
            status,
            output_path,
            elapsed_ms,
            error,
            ..
        } => {
            entry.summary.status = match status {
                JobTerminalStatus::Succeeded => {
                    entry.summary.progress_percent = 100.0;
                    JobQueueStatus::Succeeded
                }
                JobTerminalStatus::Failed => JobQueueStatus::Failed,
                JobTerminalStatus::Cancelled => JobQueueStatus::Cancelled,
            };
            if output_path.is_some() {
                entry.summary.output_path = output_path.clone();
            }
            entry.summary.error = error.clone();
            entry.summary.current_node = None;
            entry.summary.eta_seconds = None;
            entry.summary.throughput_mb_s = None;
            entry.summary.active_node_percent = None;
            entry.summary.telemetry = None;
            entry.active_node_etas.clear();
            let finished_ms = now_unix_ms();
            entry.summary.finished_at_unix_ms = Some(finished_ms);
            let computed_elapsed = if *elapsed_ms > 0 {
                *elapsed_ms
            } else if let Some(st) = entry.started_at {
                st.elapsed().as_millis() as u64
            } else if let Some(st_unix) = entry.summary.started_at_unix_ms {
                finished_ms.saturating_sub(st_unix)
            } else {
                0
            };
            entry.summary.elapsed_ms = Some(computed_elapsed);
        }
        JobEvent::LogLine { .. } => {}
    }
}

fn recompute_overall_progress(entry: &mut ManagedJob) {
    if entry.summary.total_nodes == 0 {
        return;
    }
    let sum: f32 = entry.node_percents.values().sum();
    let raw = (sum / entry.summary.total_nodes as f32).clamp(0.0, 99.9);
    entry.summary.progress_percent = entry.summary.progress_percent.max(raw);

    let max_active_eta = entry.active_node_etas.values().copied().max();
    let active_count = entry
        .node_percents
        .len()
        .saturating_sub(entry.completed_node_ids.len());
    let future_nodes = entry
        .summary
        .total_nodes
        .saturating_sub(entry.completed_node_ids.len() + active_count);

    if future_nodes == 0 {
        entry.summary.eta_seconds = max_active_eta;
    } else if let Some(started) = entry.started_at {
        let elapsed = started.elapsed().as_secs_f64();
        let pct = entry.summary.progress_percent as f64;
        if pct >= 1.5 && elapsed >= 2.0 {
            let global_eta = (elapsed * (100.0 - pct) / pct).round() as u64;
            entry.summary.eta_seconds = Some(max_active_eta.unwrap_or(0).max(global_eta));
        } else {
            entry.summary.eta_seconds = max_active_eta;
        }
    } else {
        entry.summary.eta_seconds = max_active_eta;
    }
}

async fn wait_until_true(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

async fn persist_history(
    jobs: &Arc<RwLock<HashMap<String, ManagedJob>>>,
    history_path: Option<&std::path::Path>,
) {
    let Some(path) = history_path else {
        return;
    };
    let mut list: Vec<JobSummary> = {
        let guard = jobs.read().await;
        guard.values().map(|m| m.summary.clone()).collect()
    };
    list.sort_by(|a, b| b.created_at_unix_ms.cmp(&a.created_at_unix_ms));
    list.truncate(MAX_HISTORY_ITEMS);

    if let Some(parent) = path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            warn!("Failed to create job history directory: {e}");
            return;
        }
    }
    if let Ok(json) = serde_json::to_string_pretty(&list) {
        let tmp = path.with_extension("part.json");
        if tokio::fs::write(&tmp, json).await.is_ok() {
            let _ = ScratchManager::commit_atomic(&tmp, path).await;
        }
    }
}

fn compute_job_display_name(spec: &JobSpec) -> Option<String> {
    if let JobOutputMode::Demux { output_dir, .. } = &spec.output {
        let first_input = spec.inputs.first()?;
        let file_name = first_input.file_name()?.to_string_lossy().to_string();
        let file_stem = first_input
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();

        let norm = |p: &std::path::Path| -> String {
            p.to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        };

        let same_as_parent = first_input
            .parent()
            .is_some_and(|parent| norm(parent) == norm(output_dir));
        let dir_name_lower = output_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let looks_like_subfolder = !file_stem.is_empty() && dir_name_lower.contains(&file_stem);

        if same_as_parent || !looks_like_subfolder {
            return Some(format!("Demux: {file_name}"));
        }
    }
    None
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_managed(job_id: &str, status: JobQueueStatus) -> (ManagedJob, watch::Receiver<bool>) {
        let (cancel_tx, _) = watch::channel(false);
        let (force_start_tx, force_start_rx) = watch::channel(false);
        let job = ManagedJob {
            summary: JobSummary {
                job_id: job_id.into(),
                display_name: None,
                status,
                total_nodes: 0,
                completed_nodes: 0,
                progress_percent: 0.0,
                current_node: None,
                output_path: None,
                error: None,
                created_at_unix_ms: 0,
                started_at_unix_ms: None,
                finished_at_unix_ms: None,
                elapsed_ms: None,
                eta_seconds: None,
                throughput_mb_s: None,
                active_node_percent: None,
                telemetry: None,
            },
            node_percents: HashMap::new(),
            active_node_etas: HashMap::new(),
            completed_node_ids: HashSet::new(),
            started_at: Some(Instant::now()),
            cancel_tx,
            force_start_tx,
        };
        (job, force_start_rx)
    }

    #[tokio::test]
    async fn overall_progress_is_strictly_monotonic_with_parallel_nodes() {
        let manager = JobManager::new(HashMap::new(), PathBuf::from("."), 2, None, 1);
        let (m, _) = make_managed("j_mono", JobQueueStatus::Running);
        manager.jobs.write().await.insert("j_mono".into(), m);

        let events = [
            JobEvent::JobStarted {
                job_id: "j_mono".into(),
                total_nodes: 3,
            },
            JobEvent::NodeProgress {
                job_id: "j_mono".into(),
                node_id: "n1".into(),
                percent: 75.0,
                throughput_mb_s: None,
                eta_seconds: Some(10),
                telemetry: None,
            },
            JobEvent::NodeProgress {
                job_id: "j_mono".into(),
                node_id: "n2".into(),
                percent: 10.0,
                throughput_mb_s: None,
                eta_seconds: Some(30),
                telemetry: None,
            },
            // Regression on n1 must not decrease overall progress or n1's progress
            JobEvent::NodeProgress {
                job_id: "j_mono".into(),
                node_id: "n1".into(),
                percent: 60.0,
                throughput_mb_s: None,
                eta_seconds: Some(12),
                telemetry: None,
            },
            JobEvent::NodeCompleted {
                job_id: "j_mono".into(),
                node_id: "n1".into(),
                elapsed_ms: 100,
            },
            JobEvent::NodeCompleted {
                job_id: "j_mono".into(),
                node_id: "n2".into(),
                elapsed_ms: 120,
            },
            JobEvent::NodeProgress {
                job_id: "j_mono".into(),
                node_id: "n3".into(),
                percent: 50.0,
                throughput_mb_s: None,
                eta_seconds: Some(5),
                telemetry: None,
            },
        ];

        let mut last = 0.0f32;
        for ev in &events {
            update_summary_from_event(&manager.jobs, "j_mono", ev).await;
            let cur = manager.get_status("j_mono").await.unwrap().progress_percent;
            assert!(
                cur >= last,
                "Progress must be monotonic: before={last}, after={cur}"
            );
            last = cur;
        }
        assert!((last - 83.333).abs() < 0.2, "Expected ~83.3%, got {last}");

        update_summary_from_event(
            &manager.jobs,
            "j_mono",
            &JobEvent::JobFinished {
                job_id: "j_mono".into(),
                status: JobTerminalStatus::Succeeded,
                output_path: None,
                elapsed_ms: 300,
                error: None,
            },
        )
        .await;
        let done = manager.get_status("j_mono").await.unwrap();
        assert_eq!(done.progress_percent, 100.0);
        assert_eq!(done.eta_seconds, None);
        assert!(done.started_at_unix_ms.is_some());
        assert_eq!(done.elapsed_ms, Some(300));
    }

    #[tokio::test]
    async fn force_start_wakes_queued_job_immediately() {
        let manager = JobManager::new(HashMap::new(), PathBuf::from("."), 2, None, 1);
        let (queued, mut rx_q) = make_managed("j_queued", JobQueueStatus::Queued);
        let (running, _) = make_managed("j_run", JobQueueStatus::Running);
        {
            let mut guard = manager.jobs.write().await;
            guard.insert("j_queued".into(), queued);
            guard.insert("j_run".into(), running);
        }

        assert!(!manager.force_start_job("j_run").await);
        assert!(!manager.force_start_job("missing").await);
        assert!(manager.force_start_job("j_queued").await);
        assert!(*rx_q.borrow_and_update());
    }

    #[test]
    fn compute_job_display_name_handles_demux_without_subfolder() {
        use nexusmuxer_protocol::CleanupPolicy;
        let base_spec = |out_dir: &str| JobSpec {
            job_id: "j1".into(),
            inputs: vec![PathBuf::from(r"D:\Movies\Interstellar.mkv")],
            output: JobOutputMode::Demux {
                output_dir: PathBuf::from(out_dir),
                filename_prefix: None,
                extract_chapters: true,
                extract_attachments: false,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars: Vec::new(),
            },
            scratch_dir: None,
            track_ops: Vec::new(),
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            verify_output: false,
        };

        assert_eq!(
            compute_job_display_name(&base_spec(r"D:\Movies")),
            Some("Demux: Interstellar.mkv".to_string())
        );
        assert_eq!(
            compute_job_display_name(&base_spec(r"E:\Exports")),
            Some("Demux: Interstellar.mkv".to_string())
        );
        assert_eq!(
            compute_job_display_name(&base_spec(r"D:\Movies\Interstellar_demux")),
            None
        );
    }

    #[tokio::test]
    async fn active_output_paths_includes_only_queued_and_running_jobs() {
        let manager = JobManager::new(HashMap::new(), PathBuf::from("."), 2, None, 1);
        let (mut queued, _) = make_managed("j_q", JobQueueStatus::Queued);
        queued.summary.output_path = Some(PathBuf::from(r"D:\Out\Alpha_Muxed.mkv"));
        let (mut running, _) = make_managed("j_r", JobQueueStatus::Running);
        running.summary.output_path = Some(PathBuf::from(r"D:\Out\beta_muxed.mkv"));
        let (mut done, _) = make_managed("j_d", JobQueueStatus::Succeeded);
        done.summary.output_path = Some(PathBuf::from(r"D:\Out\gamma_muxed.mkv"));
        {
            let mut guard = manager.jobs.write().await;
            guard.insert("j_q".into(), queued);
            guard.insert("j_r".into(), running);
            guard.insert("j_d".into(), done);
        }

        let active = manager.active_output_paths().await;
        assert!(active.contains(&normalize_path_key(std::path::Path::new(r"d:\out\alpha_muxed.mkv"))));
        assert!(active.contains(&normalize_path_key(std::path::Path::new(r"D:\Out\beta_muxed.mkv"))));
        assert!(!active.contains(&normalize_path_key(std::path::Path::new(r"D:\Out\gamma_muxed.mkv"))));
    }
}
