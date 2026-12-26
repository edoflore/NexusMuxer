use crate::scratch::{remove_dir_all_with_retry, remove_file_with_retry, ScratchManager};
use crate::supervisor::{
    run_supervised, run_supervised_pipe, PipeStageSpec, RunCommandSpec, RunPipeSpec,
    SupervisorError,
};
use nexusmuxer_protocol::{
    CleanupPolicy, DagNode, DagPlan, JobEvent, JobTerminalStatus, LogLevel, NodeResource,
    ToolKind,
};
use nexusmuxer_win32::{ProcessPriority, Win32JobObject};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{error, info, warn};

#[derive(Debug, Error)]
pub enum DagError {
    #[error("Empty DAG: no nodes to execute")]
    EmptyPlan,

    #[error("Duplicate node ID in DAG: {0}")]
    DuplicateNodeId(String),

    #[error("Missing dependency '{dep}' required by node '{node}'")]
    MissingDependency { node: String, dep: String },

    #[error("Cycle detected in dependency graph (invalid DAG)")]
    CycleDetected,

    #[error("Win32 Job Object error: {0}")]
    JobObjectFailed(std::io::Error),

    #[error("Scratch workspace error: {0}")]
    ScratchIo(#[from] std::io::Error),

    #[error("Node '{node_id}' failed: {source}")]
    NodeFailed {
        node_id: String,
        #[source]
        source: SupervisorError,
    },

    #[error("Job cancelled by user")]
    Cancelled,
}

/// Optional upstream process whose `stdout` is streamed in RAM
/// directly into the node's main process `stdin` (e.g. `ffmpeg | dovi_tool`).
#[derive(Debug, Clone)]
pub struct PipeProducerSpec {
    pub tool: ToolKind,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
}

/// A single executable DAG step (disk-staged or in-RAM streaming pipe).
#[derive(Debug, Clone)]
pub struct ExecutableNode {
    pub id: String,
    pub label: String,
    pub tool: ToolKind,
    pub resource: NodeResource,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
    /// If `Some`, executes `producer | program` in memory without writing intermediate files to disk.
    pub pipe_producer: Option<PipeProducerSpec>,
    pub depends_on: Vec<String>,
    /// Final output files produced by this node (used for cache/checkpointing and dry-run).
    pub expected_outputs: Vec<PathBuf>,
    /// `(part_file, final_file)` pairs to commit atomically after exit code 0.
    pub atomic_commits: Vec<(PathBuf, PathBuf)>,
    pub duration_hint_ms: Option<u64>,
}

impl ExecutableNode {
    /// Deterministic command fingerprint (including any piped producer):
    /// if arguments or executable change, the checkpoint is automatically invalidated.
    pub fn fingerprint(&self) -> String {
        let base = format!("{}|{}", self.program.display(), self.args.join("\x1f"));
        match &self.pipe_producer {
            Some(prod) => format!(
                "{}|{}||PIPE||{}",
                prod.program.display(),
                prod.args.join("\x1f"),
                base
            ),
            None => base,
        }
    }

    pub fn to_protocol_node(&self) -> DagNode {
        let mut preview = Vec::new();
        let tool_label = if let Some(prod) = &self.pipe_producer {
            preview.push(prod.program.display().to_string());
            preview.extend(prod.args.iter().cloned());
            preview.push("|".to_string());
            format!(
                "{} | {}",
                prod.tool.windows_filename(),
                self.tool.windows_filename()
            )
        } else {
            self.tool.windows_filename().to_string()
        };

        preview.push(self.program.display().to_string());
        preview.extend(self.args.iter().cloned());

        DagNode {
            id: self.id.clone(),
            label: self.label.clone(),
            tool: tool_label,
            resource: self.resource,
            depends_on: self.depends_on.clone(),
            command_preview: preview,
            expected_outputs: self.expected_outputs.clone(),
        }
    }
}

/// Complete executable plan for a NexusMuxer job, with separate concurrency limits
/// for CPU/I/O nodes and GPU (NVENC/CUDA) nodes.
#[derive(Debug, Clone)]
pub struct DagExecutionPlan {
    pub job_id: String,
    pub scratch_root: PathBuf,
    pub final_output_path: Option<PathBuf>,
    pub demux_output_dir: Option<PathBuf>,
    pub bluray_folder_output: Option<PathBuf>,
    pub cleanup_policy: CleanupPolicy,
    pub max_parallel_cpu: usize,
    pub max_parallel_gpu: usize,
    pub priority: ProcessPriority,
    pub nodes: Vec<ExecutableNode>,
}

impl DagExecutionPlan {
    /// Converts the plan into the GUI-serializable format (useful for dry-run).
    pub fn to_protocol_plan(&self) -> DagPlan {
        let scratch = ScratchManager::new(&self.scratch_root, &self.job_id);
        DagPlan {
            job_id: self.job_id.clone(),
            scratch_workspace: scratch.workspace_dir().to_path_buf(),
            nodes: self.nodes.iter().map(ExecutableNode::to_protocol_node).collect(),
        }
    }

    /// Verifies that the graph is non-empty and has no duplicate IDs, missing dependencies, or cycles.
    pub fn validate(&self) -> Result<(), DagError> {
        if self.nodes.is_empty() {
            return Err(DagError::EmptyPlan);
        }

        let mut ids = HashSet::with_capacity(self.nodes.len());
        for node in &self.nodes {
            if !ids.insert(node.id.as_str()) {
                return Err(DagError::DuplicateNodeId(node.id.clone()));
            }
        }

        let mut in_degree: HashMap<&str, usize> = HashMap::with_capacity(self.nodes.len());
        let mut adj: HashMap<&str, Vec<&str>> = HashMap::with_capacity(self.nodes.len());

        for node in &self.nodes {
            in_degree.entry(node.id.as_str()).or_insert(0);
            for dep in &node.depends_on {
                if !ids.contains(dep.as_str()) {
                    return Err(DagError::MissingDependency {
                        node: node.id.clone(),
                        dep: dep.clone(),
                    });
                }
                adj.entry(dep.as_str()).or_default().push(node.id.as_str());
                *in_degree.entry(node.id.as_str()).or_insert(0) += 1;
            }
        }

        let mut queue: VecDeque<&str> = in_degree
            .iter()
            .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
            .collect();
        let mut visited = 0usize;

        while let Some(u) = queue.pop_front() {
            visited += 1;
            if let Some(children) = adj.get(u) {
                for &v in children {
                    if let Some(d) = in_degree.get_mut(v) {
                        *d -= 1;
                        if *d == 0 {
                            queue.push_back(v);
                        }
                    }
                }
            }
        }

        if visited != self.nodes.len() {
            return Err(DagError::CycleDetected);
        }

        Ok(())
    }
}

pub struct DagExecutor;

impl DagExecutor {
    /// Executes the DAG in parallel while respecting dependencies, the dual semaphore
    /// (`max_parallel_cpu` vs `max_parallel_gpu`), disk checkpoints, and the Win32 Job Object.
    pub async fn execute(
        plan: DagExecutionPlan,
        event_tx: mpsc::UnboundedSender<JobEvent>,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), DagError> {
        plan.validate()?;

        let job_start = Instant::now();
        let job_object = Arc::new(Win32JobObject::new().map_err(DagError::JobObjectFailed)?);

        let mut scratch = ScratchManager::new(&plan.scratch_root, &plan.job_id);
        scratch.init().await?;

        let _ = event_tx.send(JobEvent::JobStarted {
            job_id: plan.job_id.clone(),
            total_nodes: plan.nodes.len(),
        });

        let max_cpu = plan.max_parallel_cpu.max(1);
        let max_gpu = plan.max_parallel_gpu.max(1);

        let nodes_by_id: HashMap<String, ExecutableNode> = plan
            .nodes
            .iter()
            .cloned()
            .map(|n| (n.id.clone(), n))
            .collect();

        let mut remaining_deps: HashMap<String, usize> = HashMap::new();
        let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
        let mut ready_cpu: VecDeque<String> = VecDeque::new();
        let mut ready_gpu: VecDeque<String> = VecDeque::new();

        for node in &plan.nodes {
            remaining_deps.insert(node.id.clone(), node.depends_on.len());
            if node.depends_on.is_empty() {
                push_ready(node, &mut ready_cpu, &mut ready_gpu);
            }
            for dep in &node.depends_on {
                dependents
                    .entry(dep.clone())
                    .or_default()
                    .push(node.id.clone());
            }
        }

        let mut completed_count = 0usize;
        let total_nodes = plan.nodes.len();
        let mut running_cpu = 0usize;
        let mut running_gpu = 0usize;
        let mut running_heavy_io = false;
        let mut running: JoinSet<(String, Result<u64, SupervisorError>)> = JoinSet::new();
        let mut committed_external_outputs: Vec<PathBuf> = Vec::new();

        let outcome: Result<(), DagError> = async {
            while completed_count < total_nodes {
                if *cancel_rx.borrow() {
                    return Err(DagError::Cancelled);
                }

                loop {
                    let mut progressed = false;

                    while running_cpu < max_cpu && !running_heavy_io {
                        let Some(front_id) = ready_cpu.front() else {
                            break;
                        };
                        let front_node = &nodes_by_id[front_id];
                        let front_is_heavy = is_heavy_sequential_io_node(front_node);
                        if front_is_heavy
                            && running_cpu > 0
                            && !scratch.is_node_cached(
                                &front_node.id,
                                &front_node.fingerprint(),
                                &front_node.expected_outputs,
                            )
                        {
                            // Wait for active CpuIo nodes to finish to avoid
                            // disk thrashing and CPU starvation on mkvextract's single thread.
                            break;
                        }
                        let node_id = ready_cpu.pop_front().unwrap();
                        progressed = true;
                        let node = nodes_by_id[&node_id].clone();
                        if try_reuse_cached(
                            &plan.job_id,
                            &node,
                            &scratch,
                            &event_tx,
                            &nodes_by_id,
                            &dependents,
                            &mut remaining_deps,
                            &mut ready_cpu,
                            &mut ready_gpu,
                            &mut completed_count,
                        ) {
                            continue;
                        }
                        if front_is_heavy {
                            running_heavy_io = true;
                        }
                        spawn_node(
                            &plan,
                            node,
                            &job_object,
                            &event_tx,
                            &cancel_rx,
                            &mut running,
                        );
                        running_cpu += 1;
                    }

                    while running_gpu < max_gpu {
                        let Some(node_id) = ready_gpu.pop_front() else {
                            break;
                        };
                        progressed = true;
                        let node = nodes_by_id[&node_id].clone();
                        if try_reuse_cached(
                            &plan.job_id,
                            &node,
                            &scratch,
                            &event_tx,
                            &nodes_by_id,
                            &dependents,
                            &mut remaining_deps,
                            &mut ready_cpu,
                            &mut ready_gpu,
                            &mut completed_count,
                        ) {
                            continue;
                        }
                        spawn_node(
                            &plan,
                            node,
                            &job_object,
                            &event_tx,
                            &cancel_rx,
                            &mut running,
                        );
                        running_gpu += 1;
                    }

                    if !progressed {
                        break;
                    }
                }

                if completed_count >= total_nodes {
                    break;
                }

                let joined = tokio::select! {
                    res = running.join_next() => res,
                    _ = wait_until_cancelled(&mut cancel_rx) => {
                        return Err(DagError::Cancelled);
                    }
                };

                let Some(joined) = joined else {
                    break;
                };

                let (node_id, res) = match joined {
                    Ok(pair) => pair,
                    Err(join_err) => {
                        return Err(DagError::NodeFailed {
                            node_id: "unknown".into(),
                            source: SupervisorError::WaitFailed {
                                tool: ToolKind::Ffmpeg,
                                source: std::io::Error::other(join_err.to_string()),
                            },
                        });
                    }
                };

                match nodes_by_id[&node_id].resource {
                    NodeResource::CpuIo => {
                        running_cpu = running_cpu.saturating_sub(1);
                        if is_heavy_sequential_io_node(&nodes_by_id[&node_id]) {
                            running_heavy_io = false;
                        }
                    }
                    NodeResource::Gpu => running_gpu = running_gpu.saturating_sub(1),
                }

                match res {
                    Ok(elapsed_ms) => {
                        let node = &nodes_by_id[&node_id];
                        for (part_path, final_path) in &node.atomic_commits {
                            ScratchManager::commit_atomic(part_path, final_path).await?;
                            if !final_path.starts_with(scratch.workspace_dir()) {
                                committed_external_outputs.push(final_path.clone());
                            }
                        }
                        scratch
                            .mark_node_completed(
                                node.id.clone(),
                                node.fingerprint(),
                                node.expected_outputs.clone(),
                            )
                            .await?;

                        let _ = event_tx.send(JobEvent::NodeCompleted {
                            job_id: plan.job_id.clone(),
                            node_id: node.id.clone(),
                            elapsed_ms,
                        });

                        completed_count += 1;
                        unlock_dependents(
                            &node_id,
                            &nodes_by_id,
                            &dependents,
                            &mut remaining_deps,
                            &mut ready_cpu,
                            &mut ready_gpu,
                        );
                    }
                    Err(SupervisorError::Cancelled) => {
                        return Err(DagError::Cancelled);
                    }
                    Err(source) => {
                        let node = &nodes_by_id[&node_id];
                        if is_optional_hdr_sidecar_node(node, total_nodes, &dependents)
                            && is_missing_hdr_metadata_error(&source)
                        {
                            for (part_path, _) in &node.atomic_commits {
                                if part_path.exists() {
                                    let _ = tokio::fs::remove_file(part_path).await;
                                }
                            }
                            let msg = match node.tool {
                                ToolKind::DoviTool => {
                                    "No Dolby Vision RPU data detected in video stream: RPU.bin sidecar file skipped, demux continuing."
                                }
                                ToolKind::Hdr10PlusTool => {
                                    "No HDR10+ dynamic metadata detected in video stream: hdr10plus.json sidecar file skipped, demux continuing."
                                }
                                _ => "Optional metadata missing in video stream: sidecar skipped, demux continuing.",
                            };
                            warn!("Optional node '{}' skipped: {}", node.id, msg);
                            let _ = event_tx.send(JobEvent::LogLine {
                                job_id: plan.job_id.clone(),
                                node_id: Some(node.id.clone()),
                                level: LogLevel::Warn,
                                message: msg.to_string(),
                            });
                            let _ = event_tx.send(JobEvent::NodeProgress {
                                job_id: plan.job_id.clone(),
                                node_id: node.id.clone(),
                                percent: 100.0,
                                throughput_mb_s: None,
                                eta_seconds: Some(0),
                                telemetry: None,
                            });
                            let _ = event_tx.send(JobEvent::NodeCompleted {
                                job_id: plan.job_id.clone(),
                                node_id: node.id.clone(),
                                elapsed_ms: 0,
                            });
                            completed_count += 1;
                            unlock_dependents(
                                &node_id,
                                &nodes_by_id,
                                &dependents,
                                &mut remaining_deps,
                                &mut ready_cpu,
                                &mut ready_gpu,
                            );
                        } else {
                            return Err(DagError::NodeFailed { node_id, source });
                        }
                    }
                }
            }

            Ok(())
        }
        .await;

        if outcome.is_err() {
            running.abort_all();
            while running.join_next().await.is_some() {}
        }
        drop(job_object);

        let succeeded = outcome.is_ok();
        if !succeeded && plan.cleanup_policy == CleanupPolicy::AlwaysDelete {
            // Remove every partial `.part.*` artifact (including ones outside the scratch workspace).
            for node in &plan.nodes {
                for (part_path, _) in &node.atomic_commits {
                    if let Err(e) = remove_file_with_retry(part_path).await {
                        warn!(
                            "Failed to remove partial file '{}': {e}",
                            part_path.display()
                        );
                    }
                }
            }
            // Remove outputs committed outside the scratch workspace (e.g. partial Demux tracks).
            for out_path in &committed_external_outputs {
                if let Err(e) = remove_file_with_retry(out_path).await {
                    warn!(
                        "Failed to remove partial output '{}': {e}",
                        out_path.display()
                    );
                }
            }
            if let Some(bd_dir) = &plan.bluray_folder_output {
                for sub in ["BDMV", "CERTIFICATE"] {
                    let sub_path = bd_dir.join(sub);
                    if sub_path.exists() {
                        if let Err(e) = remove_dir_all_with_retry(&sub_path).await {
                            warn!(
                                "Failed to remove Blu-ray temp directory '{}': {e}",
                                sub_path.display()
                            );
                        }
                    }
                }
                let _ = tokio::fs::remove_dir(bd_dir).await;
            }
            if let Some(demux_dir) = &plan.demux_output_dir {
                // Only remove the directory if completely empty so existing user files are untouched.
                let _ = tokio::fs::remove_dir(demux_dir).await;
            }
        }
        if let Err(e) = scratch.apply_cleanup(plan.cleanup_policy, succeeded).await {
            error!("Error while cleaning up scratch directory: {e}");
        }

        let elapsed_ms = job_start.elapsed().as_millis() as u64;
        let (status, error_msg, out_path) = match &outcome {
            Ok(()) => (
                JobTerminalStatus::Succeeded,
                None,
                plan.final_output_path.clone(),
            ),
            Err(DagError::Cancelled) => (
                JobTerminalStatus::Cancelled,
                Some("Cancelled by user".into()),
                None,
            ),
            Err(e) => (JobTerminalStatus::Failed, Some(e.to_string()), None),
        };

        let _ = event_tx.send(JobEvent::JobFinished {
            job_id: plan.job_id,
            status,
            output_path: out_path,
            elapsed_ms,
            error: error_msg,
        });

        outcome
    }
}

fn is_optional_hdr_sidecar_node(
    node: &ExecutableNode,
    total_nodes: usize,
    dependents: &HashMap<String, Vec<String>>,
) -> bool {
    let has_dependents = dependents
        .get(&node.id)
        .is_some_and(|children| !children.is_empty());
    if has_dependents {
        return false;
    }
    node.id == "demux_extra_rpu"
        || node.id == "demux_extra_hdr10plus"
        || (total_nodes > 1
            && (node.id.starts_with("extract_rpu_only_op")
                || node.id.starts_with("extract_rpu_pipe_op")))
}

fn is_missing_hdr_metadata_error(err: &SupervisorError) -> bool {
    let SupervisorError::NonZeroExit { tool, tail, .. } = err else {
        return false;
    };
    let low = tail.to_ascii_lowercase();
    match tool {
        ToolKind::DoviTool => {
            low.contains("no rpu was found")
                || low.contains("no rpu found")
                || low.contains("doesn't contain rpu")
                || low.contains("does not contain rpu")
        }
        ToolKind::Hdr10PlusTool => {
            low.contains("doesn't contain dynamic metadata")
                || low.contains("does not contain dynamic metadata")
                || low.contains("no dynamic metadata")
                || low.contains("no hdr10+ metadata")
        }
        _ => false,
    }
}

/// Identifies heavy sequential extraction nodes (`mkvextract tracks`) that linearly read
/// the entire container (70-400 GB) on a single thread: isolating them from other
/// `CpuIo` nodes prevents disk seek thrashing and CPU starvation against `ffmpeg -threads 0`.
/// Fast `chapters`/`attachments`-only extractions (~50 ms via SeekHead) do not block.
fn is_heavy_sequential_io_node(node: &ExecutableNode) -> bool {
    node.tool == ToolKind::MkvExtract && node.args.iter().any(|a| a == "tracks")
}

fn push_ready(
    node: &ExecutableNode,
    ready_cpu: &mut VecDeque<String>,
    ready_gpu: &mut VecDeque<String>,
) {
    match node.resource {
        NodeResource::CpuIo => {
            if is_heavy_sequential_io_node(node) {
                ready_cpu.push_front(node.id.clone());
            } else {
                ready_cpu.push_back(node.id.clone());
            }
        }
        NodeResource::Gpu => ready_gpu.push_back(node.id.clone()),
    }
}

#[allow(clippy::too_many_arguments)]
fn try_reuse_cached(
    job_id: &str,
    node: &ExecutableNode,
    scratch: &ScratchManager,
    event_tx: &mpsc::UnboundedSender<JobEvent>,
    nodes_by_id: &HashMap<String, ExecutableNode>,
    dependents: &HashMap<String, Vec<String>>,
    remaining_deps: &mut HashMap<String, usize>,
    ready_cpu: &mut VecDeque<String>,
    ready_gpu: &mut VecDeque<String>,
    completed_count: &mut usize,
) -> bool {
    let fingerprint = node.fingerprint();
    if !scratch.is_node_cached(&node.id, &fingerprint, &node.expected_outputs) {
        return false;
    }

    info!("Node '{}' reused from scratch cache", node.id);
    let _ = event_tx.send(JobEvent::NodeStarted {
        job_id: job_id.to_string(),
        node_id: node.id.clone(),
        label: node.label.clone(),
        reused_from_cache: true,
    });
    let _ = event_tx.send(JobEvent::NodeCompleted {
        job_id: job_id.to_string(),
        node_id: node.id.clone(),
        elapsed_ms: 0,
    });

    *completed_count += 1;
    unlock_dependents(
        &node.id,
        nodes_by_id,
        dependents,
        remaining_deps,
        ready_cpu,
        ready_gpu,
    );
    true
}

fn spawn_node(
    plan: &DagExecutionPlan,
    node: ExecutableNode,
    job_object: &Arc<Win32JobObject>,
    event_tx: &mpsc::UnboundedSender<JobEvent>,
    cancel_rx: &watch::Receiver<bool>,
    running: &mut JoinSet<(String, Result<u64, SupervisorError>)>,
) {
    let _ = event_tx.send(JobEvent::NodeStarted {
        job_id: plan.job_id.clone(),
        node_id: node.id.clone(),
        label: node.label.clone(),
        reused_from_cache: false,
    });

    let jo = Arc::clone(job_object);
    let tx = event_tx.clone();
    let rx = cancel_rx.clone();
    let job_id = plan.job_id.clone();
    let priority = plan.priority;

    if let Some(prod) = node.pipe_producer {
        let pipe_spec = RunPipeSpec {
            job_id,
            node_id: node.id.clone(),
            producer: PipeStageSpec {
                tool: prod.tool,
                program: prod.program,
                args: prod.args,
                working_dir: prod.working_dir,
            },
            consumer: PipeStageSpec {
                tool: node.tool,
                program: node.program,
                args: node.args,
                working_dir: node.working_dir,
            },
            priority,
            duration_hint_ms: node.duration_hint_ms,
        };
        running.spawn(async move {
            let res = run_supervised_pipe(pipe_spec, jo, tx, rx)
                .await
                .map(|r| r.elapsed_ms);
            (node.id, res)
        });
    } else {
        let spec = RunCommandSpec {
            job_id,
            node_id: node.id.clone(),
            tool: node.tool,
            program: node.program,
            args: node.args,
            working_dir: node.working_dir,
            priority,
            duration_hint_ms: node.duration_hint_ms,
        };
        running.spawn(async move {
            let res = run_supervised(spec, jo, tx, rx)
                .await
                .map(|r| r.elapsed_ms);
            (node.id, res)
        });
    }
}

fn unlock_dependents(
    completed_id: &str,
    nodes_by_id: &HashMap<String, ExecutableNode>,
    dependents: &HashMap<String, Vec<String>>,
    remaining_deps: &mut HashMap<String, usize>,
    ready_cpu: &mut VecDeque<String>,
    ready_gpu: &mut VecDeque<String>,
) {
    if let Some(children) = dependents.get(completed_id) {
        for child in children {
            if let Some(deg) = remaining_deps.get_mut(child) {
                *deg -= 1;
                if *deg == 0 {
                    if let Some(child_node) = nodes_by_id.get(child) {
                        push_ready(child_node, ready_cpu, ready_gpu);
                    }
                }
            }
        }
    }
}

async fn wait_until_cancelled(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_node(id: &str, resource: NodeResource, deps: &[&str]) -> ExecutableNode {
        ExecutableNode {
            id: id.into(),
            label: id.into(),
            tool: ToolKind::Ffmpeg,
            resource,
            program: PathBuf::from("ffmpeg.exe"),
            args: vec!["-version".into()],
            working_dir: None,
            pipe_producer: None,
            depends_on: deps.iter().map(|s| (*s).to_string()).collect(),
            expected_outputs: vec![],
            atomic_commits: vec![],
            duration_hint_ms: None,
        }
    }

    fn plan_with(nodes: Vec<ExecutableNode>) -> DagExecutionPlan {
        DagExecutionPlan {
            job_id: "test".into(),
            scratch_root: std::env::temp_dir(),
            final_output_path: None,
            demux_output_dir: None,
            bluray_folder_output: None,
            cleanup_policy: CleanupPolicy::AlwaysDelete,
            max_parallel_cpu: 2,
            max_parallel_gpu: 1,
            priority: ProcessPriority::BelowNormal,
            nodes,
        }
    }

    #[test]
    fn rejects_cycle_and_missing_dep() {
        let cyclic = plan_with(vec![
            dummy_node("a", NodeResource::CpuIo, &["b"]),
            dummy_node("b", NodeResource::Gpu, &["a"]),
        ]);
        assert!(matches!(cyclic.validate(), Err(DagError::CycleDetected)));

        let missing = plan_with(vec![dummy_node("a", NodeResource::CpuIo, &["nope"])]);
        assert!(matches!(
            missing.validate(),
            Err(DagError::MissingDependency { .. })
        ));
    }

    #[test]
    fn formats_pipe_node_preview_and_fingerprint() {
        let mut node = dummy_node("dv_pipe", NodeResource::CpuIo, &[]);
        node.tool = ToolKind::DoviTool;
        node.program = PathBuf::from("dovi_tool.exe");
        node.args = vec!["remove".into(), "-".into(), "-o".into(), "out.hevc".into()];
        node.pipe_producer = Some(PipeProducerSpec {
            tool: ToolKind::Ffmpeg,
            program: PathBuf::from("ffmpeg.exe"),
            args: vec!["-i".into(), "in.mkv".into(), "-f".into(), "hevc".into(), "-".into()],
            working_dir: None,
        });

        let proto = node.to_protocol_node();
        assert_eq!(proto.tool, "ffmpeg.exe | dovi_tool.exe");
        assert!(proto.command_preview.iter().any(|tok| tok == "|"));
        assert!(node.fingerprint().contains("||PIPE||"));
    }

    #[test]
    fn recognizes_missing_dv_and_hdr10plus_sidecar_exits() {
        let rpu_err = SupervisorError::NonZeroExit {
            tool: ToolKind::DoviTool,
            code: Some(1),
            tail: "Error: No RPU was found in input file".into(),
        };
        assert!(is_missing_hdr_metadata_error(&rpu_err));

        let hdr_err = SupervisorError::NonZeroExit {
            tool: ToolKind::Hdr10PlusTool,
            code: Some(1),
            tail: "Error: File doesn't contain dynamic metadata".into(),
        };
        assert!(is_missing_hdr_metadata_error(&hdr_err));

        let io_err = SupervisorError::NonZeroExit {
            tool: ToolKind::DoviTool,
            code: Some(1),
            tail: "Error: Permission denied".into(),
        };
        assert!(!is_missing_hdr_metadata_error(&io_err));

        let mut deps = HashMap::new();
        let sidecar = dummy_node("demux_extra_rpu", NodeResource::CpuIo, &[]);
        assert!(is_optional_hdr_sidecar_node(&sidecar, 3, &deps));

        deps.insert("demux_extra_rpu".into(), vec!["mux_mkv_final".into()]);
        assert!(!is_optional_hdr_sidecar_node(&sidecar, 3, &deps));
    }

    #[test]
    fn classifies_mkvextract_tracks_as_heavy_sequential_io() {
        let mut tracks_node = dummy_node("mkv_tracks", NodeResource::CpuIo, &[]);
        tracks_node.tool = ToolKind::MkvExtract;
        tracks_node.args = vec![
            "--ui-language".into(),
            "en".into(),
            "movie.mkv".into(),
            "tracks".into(),
            "0:video.part.hevc".into(),
        ];
        assert!(is_heavy_sequential_io_node(&tracks_node));

        let mut chapters_node = dummy_node("mkv_chapters", NodeResource::CpuIo, &[]);
        chapters_node.tool = ToolKind::MkvExtract;
        chapters_node.args = vec![
            "--ui-language".into(),
            "en".into(),
            "movie.mkv".into(),
            "chapters".into(),
            "chapters.part.xml".into(),
        ];
        assert!(!is_heavy_sequential_io_node(&chapters_node));
    }

    #[tokio::test]
    async fn always_delete_removes_scratch_and_external_part_files_on_failure() {
        let base = std::env::temp_dir().join(format!(
            "nexmux_dag_clean_{}",
            ScratchManager::generate_job_id()
        ));
        let scratch_root = base.join("scratch");
        let out_dir = base.join("out");
        tokio::fs::create_dir_all(&scratch_root).await.unwrap();
        tokio::fs::create_dir_all(&out_dir).await.unwrap();

        let ext_part = out_dir.join("movie_muxed.part.mkv");
        let ext_final = out_dir.join("movie_muxed.mkv");
        tokio::fs::write(&ext_part, b"partial-data").await.unwrap();

        let mut fail_node = dummy_node("fail_step", NodeResource::CpuIo, &[]);
        fail_node.program = PathBuf::from("nonexistent_nexmux_tool_xyz.exe");
        fail_node.atomic_commits = vec![(ext_part.clone(), ext_final)];

        let plan = DagExecutionPlan {
            job_id: "clean_always".into(),
            scratch_root: scratch_root.clone(),
            final_output_path: None,
            demux_output_dir: None,
            bluray_folder_output: None,
            cleanup_policy: CleanupPolicy::AlwaysDelete,
            max_parallel_cpu: 1,
            max_parallel_gpu: 1,
            priority: ProcessPriority::BelowNormal,
            nodes: vec![fail_node],
        };
        let ws = ScratchManager::new(&scratch_root, "clean_always")
            .workspace_dir()
            .to_path_buf();

        let (tx, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let res = DagExecutor::execute(plan, tx, cancel_rx).await;
        assert!(res.is_err());
        assert!(!ws.exists(), "scratch workspace must be removed");
        assert!(!ext_part.exists(), "external .part file must be removed");

        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn delete_on_success_keeps_scratch_and_part_files_on_failure() {
        let base = std::env::temp_dir().join(format!(
            "nexmux_dag_keep_{}",
            ScratchManager::generate_job_id()
        ));
        let scratch_root = base.join("scratch");
        let out_dir = base.join("out");
        tokio::fs::create_dir_all(&scratch_root).await.unwrap();
        tokio::fs::create_dir_all(&out_dir).await.unwrap();

        let ext_part = out_dir.join("movie_muxed.part.mkv");
        let ext_final = out_dir.join("movie_muxed.mkv");
        tokio::fs::write(&ext_part, b"partial-data").await.unwrap();

        let mut fail_node = dummy_node("fail_step", NodeResource::CpuIo, &[]);
        fail_node.program = PathBuf::from("nonexistent_nexmux_tool_xyz.exe");
        fail_node.atomic_commits = vec![(ext_part.clone(), ext_final)];

        let plan = DagExecutionPlan {
            job_id: "keep_on_err".into(),
            scratch_root: scratch_root.clone(),
            final_output_path: None,
            demux_output_dir: None,
            bluray_folder_output: None,
            cleanup_policy: CleanupPolicy::DeleteOnSuccessKeepOnError,
            max_parallel_cpu: 1,
            max_parallel_gpu: 1,
            priority: ProcessPriority::BelowNormal,
            nodes: vec![fail_node],
        };
        let ws = ScratchManager::new(&scratch_root, "keep_on_err")
            .workspace_dir()
            .to_path_buf();

        let (tx, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let res = DagExecutor::execute(plan, tx, cancel_rx).await;
        assert!(res.is_err());
        assert!(ws.exists(), "scratch workspace must be kept when policy keeps on error");
        assert!(ext_part.exists(), "external .part file must be kept when policy keeps on error");

        let _ = tokio::fs::remove_dir_all(&base).await;
    }
}
