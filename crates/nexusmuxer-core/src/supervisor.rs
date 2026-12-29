use nexusmuxer_protocol::{JobEvent, LogLevel, NodeTelemetry, ToolKind};
use nexusmuxer_win32::{
    disable_process_power_throttling, set_process_priority, ProcessPriority, Win32JobObject,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

const MAX_TAIL_LINES: usize = 25;
/// 4 MiB RAM buffer for optional userspace pipe fallback.
const PIPE_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// 8 MiB kernel buffer for direct Win32 OS pipe (`producer.stdout -> consumer.stdin`).
const OS_PIPE_BUFFER_BYTES: u32 = 8 * 1024 * 1024;
const STREAM_READ_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum SupervisorError {
    #[error("Job cancelled by user")]
    Cancelled,

    #[error("Failed to spawn {tool:?} ({program}): {source}")]
    SpawnFailed {
        tool: ToolKind,
        program: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{tool:?} exited with code {code:?}:\n{tail}")]
    NonZeroExit {
        tool: ToolKind,
        code: Option<i32>,
        tail: String,
    },

    #[error("I/O error during pipe streaming between {producer:?} and {consumer:?}: {source}")]
    PipeIo {
        producer: ToolKind,
        consumer: ToolKind,
        #[source]
        source: std::io::Error,
    },

    #[error("I/O error while waiting for {tool:?}: {source}")]
    WaitFailed {
        tool: ToolKind,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct RunCommandSpec {
    pub job_id: String,
    pub node_id: String,
    pub tool: ToolKind,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub priority: ProcessPriority,
    /// Total media duration in milliseconds (used to compute progress % and ETA with FFmpeg).
    pub duration_hint_ms: Option<u64>,
}

/// Single stage of an in-RAM streaming pipeline (`producer.stdout -> consumer.stdin`).
#[derive(Debug, Clone)]
pub struct PipeStageSpec {
    pub tool: ToolKind,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
}

/// Specification for direct streaming execution between two external processes without an intermediate file.
#[derive(Debug, Clone)]
pub struct RunPipeSpec {
    pub job_id: String,
    pub node_id: String,
    pub producer: PipeStageSpec,
    pub consumer: PipeStageSpec,
    pub priority: ProcessPriority,
    pub duration_hint_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct SupervisedResult {
    pub elapsed_ms: u64,
}

/// Runs a single external process bound to the job's Win32 Job Object,
/// applying the configured CPU priority and streaming progress and logs in real time.
pub async fn run_supervised(
    spec: RunCommandSpec,
    job_object: Arc<Win32JobObject>,
    event_tx: mpsc::UnboundedSender<JobEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<SupervisedResult, SupervisorError> {
    if *cancel_rx.borrow() {
        return Err(SupervisorError::Cancelled);
    }

    let start = Instant::now();

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(dir) = &spec.working_dir {
        cmd.current_dir(dir);
    }
    crate::toolchain::apply_tool_runtime_env(&mut cmd, spec.tool, &spec.program, None);

    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|source| SupervisorError::SpawnFailed {
        tool: spec.tool,
        program: spec.program.clone(),
        source,
    })?;

    attach_child_controls(child.id(), spec.tool, spec.priority, &job_object);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tail_buf: Arc<Mutex<VecDeque<String>>> =
        Arc::new(Mutex::new(VecDeque::with_capacity(MAX_TAIL_LINES)));
    let progress_state = Arc::new(Mutex::new(ProgressThrottle::new(start, None)));

    let out_task = tokio::spawn({
        let job_id = spec.job_id.clone();
        let node_id = spec.node_id.clone();
        let tool = spec.tool;
        let duration_hint_ms = spec.duration_hint_ms;
        let event_tx = event_tx.clone();
        let tail_buf = Arc::clone(&tail_buf);
        let progress_state = Arc::clone(&progress_state);
        async move {
            if let Some(reader) = stdout {
                pump_stream(
                    reader,
                    tool,
                    &job_id,
                    &node_id,
                    duration_hint_ms,
                    LogLevel::Info,
                    &event_tx,
                    &tail_buf,
                    &progress_state,
                )
                .await;
            }
        }
    });

    let err_task = tokio::spawn({
        let job_id = spec.job_id.clone();
        let node_id = spec.node_id.clone();
        let tool = spec.tool;
        let duration_hint_ms = spec.duration_hint_ms;
        let event_tx = event_tx.clone();
        let tail_buf = Arc::clone(&tail_buf);
        let progress_state = Arc::clone(&progress_state);
        async move {
            if let Some(reader) = stderr {
                // FFmpeg, NVEncC64, SoX, and dovi_tool write normal progress output to stderr.
                pump_stream(
                    reader,
                    tool,
                    &job_id,
                    &node_id,
                    duration_hint_ms,
                    LogLevel::Debug,
                    &event_tx,
                    &tail_buf,
                    &progress_state,
                )
                .await;
            }
        }
    });

    let status = tokio::select! {
        res = child.wait() => {
            res.map_err(|source| SupervisorError::WaitFailed { tool: spec.tool, source })?
        }
        _ = wait_until_cancelled(&mut cancel_rx) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = tokio::join!(out_task, err_task);
            return Err(SupervisorError::Cancelled);
        }
    };

    let _ = tokio::join!(out_task, err_task);

    if !status.success() {
        let tail = enrich_failure_tail(spec.tool, collect_tail(&tail_buf));
        return Err(SupervisorError::NonZeroExit {
            tool: spec.tool,
            code: status.code(),
            tail,
        });
    }

    let _ = event_tx.send(JobEvent::NodeProgress {
        job_id: spec.job_id,
        node_id: spec.node_id,
        percent: 100.0,
        throughput_mb_s: None,
        eta_seconds: Some(0),
        telemetry: None,
    });

    Ok(SupervisedResult {
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

/// Runs a pair of external processes connecting `producer.stdout -> consumer.stdin`
/// via a high-bandwidth OS kernel pipe (8 MiB on Windows) or userspace fallback,
/// eliminating intermediate raw files on disk.
/// Both processes are bound to the `Win32JobObject` for instant termination.
pub async fn run_supervised_pipe(
    spec: RunPipeSpec,
    job_object: Arc<Win32JobObject>,
    event_tx: mpsc::UnboundedSender<JobEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<SupervisedResult, SupervisorError> {
    if *cancel_rx.borrow() {
        return Err(SupervisorError::Cancelled);
    }

    let start = Instant::now();

    if let Ok((read_end, write_end)) = nexusmuxer_win32::create_large_pipe(OS_PIPE_BUFFER_BYTES) {
        let (mut producer, mut consumer) = {
            let mut prod_cmd = Command::new(&spec.producer.program);
            prod_cmd
                .args(&spec.producer.args)
                .stdin(Stdio::null())
                .stdout(write_end)
                .stderr(Stdio::piped());
            if let Some(dir) = &spec.producer.working_dir {
                prod_cmd.current_dir(dir);
            }
            crate::toolchain::apply_tool_runtime_env(
                &mut prod_cmd,
                spec.producer.tool,
                &spec.producer.program,
                None,
            );
            #[cfg(windows)]
            prod_cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

            let mut cons_cmd = Command::new(&spec.consumer.program);
            cons_cmd
                .args(&spec.consumer.args)
                .stdin(read_end)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(dir) = &spec.consumer.working_dir {
                cons_cmd.current_dir(dir);
            }
            crate::toolchain::apply_tool_runtime_env(
                &mut cons_cmd,
                spec.consumer.tool,
                &spec.consumer.program,
                None,
            );
            #[cfg(windows)]
            cons_cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

            let mut producer = match prod_cmd.spawn() {
                Ok(p) => p,
                Err(source) => {
                    drop(prod_cmd);
                    drop(cons_cmd);
                    return Err(SupervisorError::SpawnFailed {
                        tool: spec.producer.tool,
                        program: spec.producer.program.clone(),
                        source,
                    });
                }
            };
            drop(prod_cmd);
            attach_child_controls(
                producer.id(),
                spec.producer.tool,
                spec.priority,
                &job_object,
            );

            let consumer = match cons_cmd.spawn() {
                Ok(c) => c,
                Err(source) => {
                    drop(cons_cmd);
                    let _ = producer.kill().await;
                    let _ = producer.wait().await;
                    return Err(SupervisorError::SpawnFailed {
                        tool: spec.consumer.tool,
                        program: spec.consumer.program.clone(),
                        source,
                    });
                }
            };
            drop(cons_cmd);
            attach_child_controls(
                consumer.id(),
                spec.consumer.tool,
                spec.priority,
                &job_object,
            );
            (producer, consumer)
        };

        let prod_stderr = producer.stderr.take();
        let cons_stdout = consumer.stdout.take();
        let cons_stderr = consumer.stderr.take();

        let prod_tail: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_TAIL_LINES)));
        let cons_tail: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_TAIL_LINES)));
        let progress_state = Arc::new(Mutex::new(ProgressThrottle::new(start, None)));

        let prod_err_task = tokio::spawn({
            let job_id = spec.job_id.clone();
            let node_id = spec.node_id.clone();
            let tool = spec.producer.tool;
            let duration_hint_ms = spec.duration_hint_ms;
            let event_tx = event_tx.clone();
            let tail_buf = Arc::clone(&prod_tail);
            let progress_state = Arc::clone(&progress_state);
            async move {
                if let Some(reader) = prod_stderr {
                    pump_stream(
                        reader,
                        tool,
                        &job_id,
                        &node_id,
                        duration_hint_ms,
                        LogLevel::Debug,
                        &event_tx,
                        &tail_buf,
                        &progress_state,
                    )
                    .await;
                }
            }
        });

        let cons_out_task = tokio::spawn({
            let job_id = spec.job_id.clone();
            let node_id = spec.node_id.clone();
            let tool = spec.consumer.tool;
            let duration_hint_ms = spec.duration_hint_ms;
            let event_tx = event_tx.clone();
            let tail_buf = Arc::clone(&cons_tail);
            let progress_state = Arc::clone(&progress_state);
            async move {
                if let Some(reader) = cons_stdout {
                    pump_stream(
                        reader,
                        tool,
                        &job_id,
                        &node_id,
                        duration_hint_ms,
                        LogLevel::Info,
                        &event_tx,
                        &tail_buf,
                        &progress_state,
                    )
                    .await;
                }
            }
        });

        let cons_err_task = tokio::spawn({
            let job_id = spec.job_id.clone();
            let node_id = spec.node_id.clone();
            let tool = spec.consumer.tool;
            let duration_hint_ms = spec.duration_hint_ms;
            let event_tx = event_tx.clone();
            let tail_buf = Arc::clone(&cons_tail);
            let progress_state = Arc::clone(&progress_state);
            async move {
                if let Some(reader) = cons_stderr {
                    pump_stream(
                        reader,
                        tool,
                        &job_id,
                        &node_id,
                        duration_hint_ms,
                        LogLevel::Debug,
                        &event_tx,
                        &tail_buf,
                        &progress_state,
                    )
                    .await;
                }
            }
        });

        let both_wait = async {
            let (p_res, c_res) = tokio::join!(producer.wait(), consumer.wait());
            (p_res, c_res)
        };

        let (prod_res, cons_res) = tokio::select! {
            pair = both_wait => pair,
            _ = wait_until_cancelled(&mut cancel_rx) => {
                let _ = producer.kill().await;
                let _ = consumer.kill().await;
                let _ = tokio::join!(producer.wait(), consumer.wait());
                let _ = tokio::join!(prod_err_task, cons_out_task, cons_err_task);
                return Err(SupervisorError::Cancelled);
            }
        };

        let _ = tokio::join!(prod_err_task, cons_out_task, cons_err_task);

        let prod_status = prod_res.map_err(|source| SupervisorError::WaitFailed {
            tool: spec.producer.tool,
            source,
        })?;
        let cons_status = cons_res.map_err(|source| SupervisorError::WaitFailed {
            tool: spec.consumer.tool,
            source,
        })?;

        if !cons_status.success() {
            return Err(SupervisorError::NonZeroExit {
                tool: spec.consumer.tool,
                code: cons_status.code(),
                tail: enrich_failure_tail(spec.consumer.tool, collect_tail(&cons_tail)),
            });
        }

        if !prod_status.success() {
            return Err(SupervisorError::NonZeroExit {
                tool: spec.producer.tool,
                code: prod_status.code(),
                tail: enrich_failure_tail(spec.producer.tool, collect_tail(&prod_tail)),
            });
        }

        let _ = event_tx.send(JobEvent::NodeProgress {
            job_id: spec.job_id,
            node_id: spec.node_id,
            percent: 100.0,
            throughput_mb_s: None,
            eta_seconds: Some(0),
            telemetry: None,
        });

        return Ok(SupervisedResult {
            elapsed_ms: start.elapsed().as_millis() as u64,
        });
    }

    let mut prod_cmd = Command::new(&spec.producer.program);
    prod_cmd
        .args(&spec.producer.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = &spec.producer.working_dir {
        prod_cmd.current_dir(dir);
    }
    crate::toolchain::apply_tool_runtime_env(
        &mut prod_cmd,
        spec.producer.tool,
        &spec.producer.program,
        None,
    );
    #[cfg(windows)]
    prod_cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let mut cons_cmd = Command::new(&spec.consumer.program);
    cons_cmd
        .args(&spec.consumer.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = &spec.consumer.working_dir {
        cons_cmd.current_dir(dir);
    }
    crate::toolchain::apply_tool_runtime_env(
        &mut cons_cmd,
        spec.consumer.tool,
        &spec.consumer.program,
        None,
    );
    #[cfg(windows)]
    cons_cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let mut producer = prod_cmd
        .spawn()
        .map_err(|source| SupervisorError::SpawnFailed {
            tool: spec.producer.tool,
            program: spec.producer.program.clone(),
            source,
        })?;
    attach_child_controls(
        producer.id(),
        spec.producer.tool,
        spec.priority,
        &job_object,
    );

    let mut consumer = match cons_cmd.spawn() {
        Ok(c) => c,
        Err(source) => {
            let _ = producer.kill().await;
            let _ = producer.wait().await;
            return Err(SupervisorError::SpawnFailed {
                tool: spec.consumer.tool,
                program: spec.consumer.program.clone(),
                source,
            });
        }
    };
    attach_child_controls(
        consumer.id(),
        spec.consumer.tool,
        spec.priority,
        &job_object,
    );

    let mut prod_stdout = producer.stdout.take().expect("producer stdout piped");
    let prod_stderr = producer.stderr.take();
    let mut cons_stdin = consumer.stdin.take().expect("consumer stdin piped");
    let cons_stdout = consumer.stdout.take();
    let cons_stderr = consumer.stderr.take();

    let prod_tail: Arc<Mutex<VecDeque<String>>> =
        Arc::new(Mutex::new(VecDeque::with_capacity(MAX_TAIL_LINES)));
    let cons_tail: Arc<Mutex<VecDeque<String>>> =
        Arc::new(Mutex::new(VecDeque::with_capacity(MAX_TAIL_LINES)));
    let pipe_bytes = Arc::new(AtomicU64::new(0));
    let progress_state = Arc::new(Mutex::new(ProgressThrottle::new(
        start,
        Some(Arc::clone(&pipe_bytes)),
    )));

    // High-bandwidth RAM streaming: producer.stdout -> consumer.stdin
    let pump_bytes_task = tokio::spawn({
        let pipe_bytes = Arc::clone(&pipe_bytes);
        async move {
            let mut buf = vec![0u8; PIPE_CHUNK_BYTES];
            let mut total_bytes: u64 = 0;
            loop {
                let n = prod_stdout.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                cons_stdin.write_all(&buf[..n]).await?;
                total_bytes = total_bytes.saturating_add(n as u64);
                pipe_bytes.store(total_bytes, Ordering::Relaxed);
            }
            let _ = cons_stdin.shutdown().await;
            drop(cons_stdin);
            Ok::<u64, std::io::Error>(total_bytes)
        }
    });

    let prod_err_task = tokio::spawn({
        let job_id = spec.job_id.clone();
        let node_id = spec.node_id.clone();
        let tool = spec.producer.tool;
        let duration_hint_ms = spec.duration_hint_ms;
        let event_tx = event_tx.clone();
        let tail_buf = Arc::clone(&prod_tail);
        let progress_state = Arc::clone(&progress_state);
        async move {
            if let Some(reader) = prod_stderr {
                pump_stream(
                    reader,
                    tool,
                    &job_id,
                    &node_id,
                    duration_hint_ms,
                    LogLevel::Debug,
                    &event_tx,
                    &tail_buf,
                    &progress_state,
                )
                .await;
            }
        }
    });

    let cons_out_task = tokio::spawn({
        let job_id = spec.job_id.clone();
        let node_id = spec.node_id.clone();
        let tool = spec.consumer.tool;
        let duration_hint_ms = spec.duration_hint_ms;
        let event_tx = event_tx.clone();
        let tail_buf = Arc::clone(&cons_tail);
        let progress_state = Arc::clone(&progress_state);
        async move {
            if let Some(reader) = cons_stdout {
                pump_stream(
                    reader,
                    tool,
                    &job_id,
                    &node_id,
                    duration_hint_ms,
                    LogLevel::Info,
                    &event_tx,
                    &tail_buf,
                    &progress_state,
                )
                .await;
            }
        }
    });

    let cons_err_task = tokio::spawn({
        let job_id = spec.job_id.clone();
        let node_id = spec.node_id.clone();
        let tool = spec.consumer.tool;
        let duration_hint_ms = spec.duration_hint_ms;
        let event_tx = event_tx.clone();
        let tail_buf = Arc::clone(&cons_tail);
        let progress_state = Arc::clone(&progress_state);
        async move {
            if let Some(reader) = cons_stderr {
                pump_stream(
                    reader,
                    tool,
                    &job_id,
                    &node_id,
                    duration_hint_ms,
                    LogLevel::Debug,
                    &event_tx,
                    &tail_buf,
                    &progress_state,
                )
                .await;
            }
        }
    });

    let both_wait = async {
        let (p_res, c_res) = tokio::join!(producer.wait(), consumer.wait());
        (p_res, c_res)
    };

    let (prod_res, cons_res) = tokio::select! {
        pair = both_wait => pair,
        _ = wait_until_cancelled(&mut cancel_rx) => {
            let _ = producer.kill().await;
            let _ = consumer.kill().await;
            let _ = tokio::join!(producer.wait(), consumer.wait());
            pump_bytes_task.abort();
            let _ = tokio::join!(prod_err_task, cons_out_task, cons_err_task);
            return Err(SupervisorError::Cancelled);
        }
    };

    let pump_res = pump_bytes_task.await;
    let _ = tokio::join!(prod_err_task, cons_out_task, cons_err_task);

    let prod_status = prod_res.map_err(|source| SupervisorError::WaitFailed {
        tool: spec.producer.tool,
        source,
    })?;
    let cons_status = cons_res.map_err(|source| SupervisorError::WaitFailed {
        tool: spec.consumer.tool,
        source,
    })?;

    if !cons_status.success() {
        return Err(SupervisorError::NonZeroExit {
            tool: spec.consumer.tool,
            code: cons_status.code(),
            tail: enrich_failure_tail(spec.consumer.tool, collect_tail(&cons_tail)),
        });
    }

    if !prod_status.success() {
        return Err(SupervisorError::NonZeroExit {
            tool: spec.producer.tool,
            code: prod_status.code(),
            tail: enrich_failure_tail(spec.producer.tool, collect_tail(&prod_tail)),
        });
    }

    if let Ok(Err(io_err)) = pump_res {
        return Err(SupervisorError::PipeIo {
            producer: spec.producer.tool,
            consumer: spec.consumer.tool,
            source: io_err,
        });
    }

    let _ = event_tx.send(JobEvent::NodeProgress {
        job_id: spec.job_id,
        node_id: spec.node_id,
        percent: 100.0,
        throughput_mb_s: None,
        eta_seconds: Some(0),
        telemetry: None,
    });

    Ok(SupervisedResult {
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

fn attach_child_controls(
    pid: Option<u32>,
    tool: ToolKind,
    priority: ProcessPriority,
    job_object: &Win32JobObject,
) {
    if let Some(pid) = pid {
        if let Err(e) = job_object.assign_pid(pid) {
            warn!("Failed to assign PID {pid} ({tool:?}) to Win32 Job Object: {e}");
        }
        if let Err(e) = set_process_priority(pid, priority) {
            debug!("Failed to set priority on PID {pid}: {e}");
        }
        if let Err(e) = disable_process_power_throttling(pid) {
            debug!("Failed to disable EcoQoS/PowerThrottling on PID {pid} ({tool:?}): {e}");
        }
    }
}

fn collect_tail(tail_buf: &Arc<Mutex<VecDeque<String>>>) -> String {
    let guard = tail_buf.lock().unwrap_or_else(|e| e.into_inner());
    guard.iter().cloned().collect::<Vec<_>>().join("\n")
}

fn enrich_failure_tail(tool: ToolKind, tail: String) -> String {
    if tool == ToolKind::Ffmpeg
        && tail
            .to_ascii_lowercase()
            .contains("driver does not support the required nvenc api version")
    {
        format!(
            "{tail}\nHint: Your NVIDIA driver does not support the NVENC API version required by bundled FFmpeg. Switch Encoder Backend to NVEncC64 (auto-negotiates NVENC API) or update your NVIDIA driver."
        )
    } else {
        tail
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

struct ProgressThrottle {
    start: Instant,
    last_emit: Instant,
    last_percent: f32,
    pipe_bytes: Option<Arc<AtomicU64>>,
    last_bytes: u64,
}

impl ProgressThrottle {
    fn new(start: Instant, pipe_bytes: Option<Arc<AtomicU64>>) -> Self {
        Self {
            start,
            last_emit: start,
            last_percent: -1.0,
            pipe_bytes,
            last_bytes: 0,
        }
    }

    /// Returns `Some((throughput_mb_s, eta_seconds))` if the update should be emitted over IPC.
    fn should_emit(
        &mut self,
        percent: f32,
        has_telemetry: bool,
        parsed_eta_seconds: Option<u64>,
    ) -> Option<(Option<f32>, Option<u64>)> {
        let clamped = percent.clamp(0.0, 100.0);
        if self.last_percent >= 0.0 && clamped < self.last_percent {
            return None;
        }
        let now = Instant::now();
        let elapsed_since_emit = now.duration_since(self.last_emit);
        let enough_time = elapsed_since_emit.as_millis() >= 250;
        let enough_delta = (clamped - self.last_percent) >= 1.0;
        let enough_telemetry_time = has_telemetry && elapsed_since_emit.as_millis() >= 1000;

        if self.last_percent < 0.0
            || clamped >= 100.0
            || (enough_time && clamped > self.last_percent)
            || enough_delta
            || enough_telemetry_time
        {
            let throughput_mb_s = self.pipe_bytes.as_ref().and_then(|counter| {
                let cur_bytes = counter.load(Ordering::Relaxed);
                let delta_bytes = cur_bytes.saturating_sub(self.last_bytes);
                self.last_bytes = cur_bytes;
                let secs = elapsed_since_emit.as_secs_f64();
                if delta_bytes > 0 && secs > 0.01 {
                    Some((delta_bytes as f64 / (1024.0 * 1024.0) / secs) as f32)
                } else {
                    None
                }
            });

            self.last_emit = now;
            self.last_percent = clamped;
            let eta = if clamped >= 100.0 {
                Some(0)
            } else if parsed_eta_seconds.is_some() {
                parsed_eta_seconds
            } else if clamped > 0.5 {
                let elapsed = now.duration_since(self.start).as_secs_f64();
                let remaining = elapsed * ((100.0 - clamped as f64) / clamped as f64);
                Some(remaining.round() as u64)
            } else {
                None
            };
            Some((throughput_mb_s, eta))
        } else {
            None
        }
    }
}

/// Reads a stream splitting on both `\n` and `\r` (essential for in-place progress bars
/// of ffmpeg, mkvmerge, MP4Box, dovi_tool, NVEncC64, SoX, and tsMuxeR).
#[allow(clippy::too_many_arguments)]
async fn pump_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    tool: ToolKind,
    job_id: &str,
    node_id: &str,
    duration_hint_ms: Option<u64>,
    default_level: LogLevel,
    event_tx: &mpsc::UnboundedSender<JobEvent>,
    tail_buf: &Arc<Mutex<VecDeque<String>>>,
    progress_state: &Arc<Mutex<ProgressThrottle>>,
) {
    let mut chunk = [0u8; STREAM_READ_CHUNK_BYTES];
    let mut line_buf: Vec<u8> = Vec::with_capacity(512);

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                let mut slice = &chunk[..n];
                while !slice.is_empty() {
                    if let Some(pos) = slice.iter().position(|&b| b == b'\n' || b == b'\r') {
                        let part = &slice[..pos];
                        if line_buf.len() < 8192 {
                            let take = part.len().min(8192 - line_buf.len());
                            line_buf.extend_from_slice(&part[..take]);
                        }
                        if !line_buf.is_empty() {
                            let lossy = String::from_utf8_lossy(&line_buf);
                            let trimmed = lossy.trim();
                            if !trimmed.is_empty() {
                                handle_line(
                                    trimmed,
                                    tool,
                                    job_id,
                                    node_id,
                                    duration_hint_ms,
                                    default_level,
                                    event_tx,
                                    tail_buf,
                                    progress_state,
                                );
                            }
                            line_buf.clear();
                        }
                        slice = &slice[pos + 1..];
                    } else {
                        if line_buf.len() < 8192 {
                            let take = slice.len().min(8192 - line_buf.len());
                            line_buf.extend_from_slice(&slice[..take]);
                        }
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }

    if !line_buf.is_empty() {
        let lossy = String::from_utf8_lossy(&line_buf);
        let trimmed = lossy.trim();
        if !trimmed.is_empty() {
            handle_line(
                trimmed,
                tool,
                job_id,
                node_id,
                duration_hint_ms,
                default_level,
                event_tx,
                tail_buf,
                progress_state,
            );
        }
    }
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[allow(clippy::too_many_arguments)]
fn handle_line(
    line: &str,
    tool: ToolKind,
    job_id: &str,
    node_id: &str,
    duration_hint_ms: Option<u64>,
    default_level: LogLevel,
    event_tx: &mpsc::UnboundedSender<JobEvent>,
    tail_buf: &Arc<Mutex<VecDeque<String>>>,
    progress_state: &Arc<Mutex<ProgressThrottle>>,
) {
    if let Some(parsed) = parse_progress_metrics(tool, line, duration_hint_ms) {
        let has_telemetry = !parsed.telemetry.is_empty();
        let emit = {
            let mut guard = progress_state.lock().unwrap_or_else(|e| e.into_inner());
            guard.should_emit(parsed.percent, has_telemetry, parsed.parsed_eta_seconds)
        };
        if let Some((throughput_mb_s, eta_seconds)) = emit {
            let telemetry = has_telemetry.then_some(parsed.telemetry);
            let _ = event_tx.send(JobEvent::NodeProgress {
                job_id: job_id.to_string(),
                node_id: node_id.to_string(),
                percent: parsed.percent.clamp(0.0, 100.0),
                throughput_mb_s,
                eta_seconds,
                telemetry,
            });
        }
        return;
    }

    let owned = line.to_string();
    {
        let mut tail = tail_buf.lock().unwrap_or_else(|e| e.into_inner());
        if tail.len() >= MAX_TAIL_LINES {
            tail.pop_front();
        }
        tail.push_back(owned.clone());
    }

    let level = if contains_ascii_ignore_case(line, "error:")
        || line
            .as_bytes()
            .get(..5)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"error"))
    {
        LogLevel::Error
    } else if contains_ascii_ignore_case(line, "warning:")
        || line
            .as_bytes()
            .get(..7)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"warning"))
    {
        LogLevel::Warn
    } else {
        default_level
    };

    let _ = event_tx.send(JobEvent::LogLine {
        job_id: job_id.to_string(),
        node_id: Some(node_id.to_string()),
        level,
        message: owned,
    });
}

/// Structured progress and live telemetry parsed from a tool's stdout/stderr line.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedProgress {
    pub percent: f32,
    pub telemetry: NodeTelemetry,
    pub parsed_eta_seconds: Option<u64>,
}

/// Extracts progress percentage (0.0..=100.0) from individual tool text output.
pub fn parse_progress_percent(
    tool: ToolKind,
    line: &str,
    duration_hint_ms: Option<u64>,
) -> Option<f32> {
    parse_progress_metrics(tool, line, duration_hint_ms).map(|p| p.percent)
}

/// Extracts progress percentage and rich live metrics (FPS, speed, frames, bitrate,
/// output size, estimated size, timecode, quality, ETA) from individual tool text output.
pub fn parse_progress_metrics(
    tool: ToolKind,
    line: &str,
    duration_hint_ms: Option<u64>,
) -> Option<ParsedProgress> {
    match tool {
        ToolKind::MkvMerge | ToolKind::MkvExtract => {
            let idx = line.find("Progress:")?;
            let after = line[idx + "Progress:".len()..].trim();
            let pct_str = after.strip_suffix('%')?.trim();
            let percent = pct_str.parse::<f32>().ok()?;
            Some(ParsedProgress {
                percent,
                telemetry: NodeTelemetry::default(),
                parsed_eta_seconds: None,
            })
        }
        ToolKind::Ffmpeg => parse_ffmpeg_progress(line, duration_hint_ms),
        ToolKind::Mp4Box => {
            let start = line.rfind('(')?;
            let end = line[start..].find("/100)")?;
            let num_str = line[start + 1..start + end].trim();
            let percent = num_str.parse::<f32>().ok()?;
            Some(ParsedProgress {
                percent,
                telemetry: NodeTelemetry::default(),
                parsed_eta_seconds: None,
            })
        }
        ToolKind::TsMuxer => {
            let idx = line.find("% complete")?;
            let before = line[..idx].trim();
            let token = before.split_whitespace().last()?;
            let percent = token.parse::<f32>().ok()?;
            Some(ParsedProgress {
                percent,
                telemetry: NodeTelemetry::default(),
                parsed_eta_seconds: None,
            })
        }
        ToolKind::NvEncC | ToolKind::QsvEncC | ToolKind::VceEncC => parse_rigaya_progress(line),
        ToolKind::VsPipe => {
            // Format: "Frame: 1234/172800 (42.50 fps)"
            let idx = line.find("Frame:")?;
            let after = line[idx + "Frame:".len()..].trim();
            let ratio = after.split_whitespace().next()?;
            let (cur, tot) = ratio.split_once('/')?;
            let cur_u = cur.trim().parse::<u64>().ok()?;
            let tot_u = tot.trim().parse::<u64>().ok()?;
            if tot_u == 0 {
                return None;
            }
            let percent = ((cur_u as f64 / tot_u as f64) * 100.0).clamp(0.0, 100.0) as f32;
            let fps = line
                .find('(')
                .and_then(|o| line[o + 1..].find("fps").map(|c| &line[o + 1..o + 1 + c]))
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v > 0.0);
            Some(ParsedProgress {
                percent,
                telemetry: NodeTelemetry {
                    fps,
                    current_frame: Some(cur_u),
                    total_frames: Some(tot_u),
                    ..Default::default()
                },
                parsed_eta_seconds: None,
            })
        }
        ToolKind::DoviTool
        | ToolKind::Hdr10PlusTool
        | ToolKind::SubtitleEdit
        | ToolKind::Tesseract => {
            let pct_idx = line.find('%')?;
            let before = line[..pct_idx].trim();
            let token = before
                .rsplit(|c: char| !(c.is_ascii_digit() || c == '.'))
                .next()?;
            if token.is_empty() {
                None
            } else {
                let v = token.parse::<f32>().ok()?;
                (0.0..=100.0).contains(&v).then_some(ParsedProgress {
                    percent: v,
                    telemetry: NodeTelemetry::default(),
                    parsed_eta_seconds: None,
                })
            }
        }
        _ => None,
    }
}

fn extract_kv_token<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let idx = line.find(key)?;
    if idx > 0 {
        let prev = line.as_bytes()[idx - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let after = line[idx + key.len()..].trim_start();
    after.split_whitespace().next()
}

fn parse_ffmpeg_size_bytes(token: &str) -> Option<u64> {
    let lower = token.to_ascii_lowercase();
    let (num_str, mult): (&str, f64) = if let Some(s) = lower.strip_suffix("gib") {
        (s, 1024.0 * 1024.0 * 1024.0)
    } else if let Some(s) = lower.strip_suffix("gb") {
        (s, 1000.0 * 1000.0 * 1000.0)
    } else if let Some(s) = lower.strip_suffix("mib") {
        (s, 1024.0 * 1024.0)
    } else if let Some(s) = lower.strip_suffix("mb") {
        (s, 1000.0 * 1000.0)
    } else if let Some(s) = lower.strip_suffix("kib") {
        (s, 1024.0)
    } else if let Some(s) = lower.strip_suffix("kb") {
        (s, 1000.0)
    } else if let Some(s) = lower.strip_suffix('b') {
        (s, 1.0)
    } else {
        return None;
    };
    let val = num_str.trim().parse::<f64>().ok()?;
    (val.is_finite() && val >= 0.0).then_some((val * mult).round() as u64)
}

fn parse_ffmpeg_bitrate_kbps(token: &str) -> Option<f32> {
    let lower = token.to_ascii_lowercase();
    let (num_str, mult): (&str, f64) = if let Some(s) = lower.strip_suffix("mbits/s") {
        (s, 1000.0)
    } else if let Some(s) = lower.strip_suffix("kbits/s") {
        (s, 1.0)
    } else if let Some(s) = lower.strip_suffix("bits/s") {
        (s, 0.001)
    } else {
        return None;
    };
    let val = num_str.trim().parse::<f64>().ok()?;
    (val.is_finite() && val > 0.0).then_some((val * mult) as f32)
}

fn parse_ffmpeg_progress(line: &str, duration_hint_ms: Option<u64>) -> Option<ParsedProgress> {
    let total_ms = duration_hint_ms.filter(|&d| d > 0)?;

    if let Some(rest) = line.strip_prefix("out_time_us=") {
        let us = rest.trim().parse::<f64>().ok()?;
        let cur_ms = (us / 1000.0).max(0.0);
        let percent = (cur_ms / total_ms as f64 * 100.0).clamp(0.0, 100.0) as f32;
        return Some(ParsedProgress {
            percent,
            telemetry: NodeTelemetry {
                processed_ms: Some(cur_ms.round() as u64),
                total_ms: Some(total_ms),
                ..Default::default()
            },
            parsed_eta_seconds: None,
        });
    }

    let time_tok = extract_kv_token(line, "time=")?;
    let current_ms = parse_hms_to_ms(time_tok)?;
    let percent = (current_ms / total_ms as f64 * 100.0) as f32;
    let clamped_pct = percent.clamp(0.0, 100.0);

    let current_frame = extract_kv_token(line, "frame=").and_then(|s| s.parse::<u64>().ok());
    let fps = extract_kv_token(line, "fps=")
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v > 0.0);
    let quality = extract_kv_token(line, "q=")
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    let output_size_bytes = extract_kv_token(line, "size=")
        .or_else(|| extract_kv_token(line, "Lsize="))
        .and_then(parse_ffmpeg_size_bytes);
    let bitrate_kbps = extract_kv_token(line, "bitrate=").and_then(parse_ffmpeg_bitrate_kbps);
    let speed = extract_kv_token(line, "speed=")
        .and_then(|s| s.strip_suffix('x'))
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v > 0.0);

    let est_output_size_bytes = match output_size_bytes {
        Some(bytes) if bytes > 0 && clamped_pct > 0.5 => {
            Some((bytes as f64 / (clamped_pct as f64 / 100.0)).round() as u64)
        }
        _ => None,
    };
    let total_frames = match current_frame {
        Some(frames) if frames > 0 && clamped_pct > 0.5 => {
            Some((frames as f64 / (clamped_pct as f64 / 100.0)).round() as u64)
        }
        _ => None,
    };

    Some(ParsedProgress {
        percent,
        telemetry: NodeTelemetry {
            fps,
            speed,
            current_frame,
            total_frames,
            bitrate_kbps,
            output_size_bytes,
            est_output_size_bytes,
            processed_ms: Some(current_ms.round() as u64),
            total_ms: Some(total_ms),
            quality,
        },
        parsed_eta_seconds: None,
    })
}

fn parse_rigaya_progress(line: &str) -> Option<ParsedProgress> {
    let open = line.find('[')?;
    let close = line[open..].find("%]")?;
    let percent = line[open + 1..open + close].trim().parse::<f32>().ok()?;
    let rest = &line[open + close + 2..];

    let current_frame = rest.find(" frames:").and_then(|idx| {
        rest[..idx]
            .split_whitespace()
            .last()
            .and_then(|tok| tok.parse::<u64>().ok())
    });
    let total_frames = match current_frame {
        Some(frames) if frames > 0 && percent > 0.5 => {
            Some((frames as f64 / (percent as f64 / 100.0)).round() as u64)
        }
        _ => None,
    };

    let fps = rest.find(" fps").and_then(|idx| {
        rest[..idx]
            .split_whitespace()
            .last()
            .and_then(|tok| tok.parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
    });

    let bitrate_kbps = rest.find(" kb/s").and_then(|idx| {
        rest[..idx]
            .split_whitespace()
            .last()
            .and_then(|tok| tok.parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
    });

    let parsed_eta_seconds = rest.find("remain ").and_then(|idx| {
        let tok = rest[idx + 7..].split([',', ' ']).next()?.trim();
        let ms = parse_hms_to_ms(tok)?;
        Some((ms / 1000.0).round() as u64)
    });

    let est_output_size_bytes = rest.find("est out size ").and_then(|idx| {
        let tok = rest[idx + 13..].split([',', ' ']).next()?.trim();
        let lower = tok.to_ascii_lowercase();
        let (num_str, mult): (&str, f64) = if let Some(s) = lower.strip_suffix("gb") {
            (s, 1024.0 * 1024.0 * 1024.0)
        } else if let Some(s) = lower.strip_suffix("mb") {
            (s, 1024.0 * 1024.0)
        } else if let Some(s) = lower.strip_suffix("kb") {
            (s, 1024.0)
        } else {
            return None;
        };
        let val = num_str.trim().parse::<f64>().ok()?;
        (val.is_finite() && val > 0.0).then_some((val * mult).round() as u64)
    });

    Some(ParsedProgress {
        percent,
        telemetry: NodeTelemetry {
            fps,
            current_frame,
            total_frames,
            bitrate_kbps,
            est_output_size_bytes,
            ..Default::default()
        },
        parsed_eta_seconds,
    })
}

fn parse_hms_to_ms(token: &str) -> Option<f64> {
    let mut parts = token.split(':');
    let h = parts.next()?.parse::<f64>().ok()?;
    let m = parts.next()?.parse::<f64>().ok()?;
    let s = parts.next()?.parse::<f64>().ok()?;
    if h < 0.0 || m < 0.0 || s < 0.0 {
        return None;
    }
    Some((h * 3600.0 + m * 60.0 + s) * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_toolchain_progress_formats() {
        assert_eq!(
            parse_progress_percent(ToolKind::MkvMerge, "Progress: 67%", None),
            Some(67.0)
        );
        assert_eq!(
            parse_progress_percent(
                ToolKind::Ffmpeg,
                "size= 1234kB time=00:00:30.00 bitrate= 333.0kbits/s speed=12.4x",
                Some(60_000)
            ),
            Some(50.0)
        );
        assert_eq!(
            parse_progress_percent(
                ToolKind::NvEncC,
                "[63.4%] 45120 frames: 210.45 fps, 14820 kb/s, remain 0:04:12",
                None
            ),
            Some(63.4)
        );
        assert_eq!(
            parse_progress_percent(
                ToolKind::QsvEncC,
                "[42.1%] 12000 frames: 185.00 fps, 11200 kb/s, remain 0:02:10",
                None
            ),
            Some(42.1)
        );
        assert_eq!(
            parse_progress_percent(
                ToolKind::VceEncC,
                "[88.9%] 95000 frames: 240.12 fps, 15100 kb/s, remain 0:00:41",
                None
            ),
            Some(88.9)
        );
        assert_eq!(
            parse_progress_percent(
                ToolKind::VsPipe,
                "Frame: 500/2000 (42.50 fps)",
                None
            ),
            Some(25.0)
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn streams_bytes_between_producer_and_consumer_on_windows() {
        let jo = Arc::new(Win32JobObject::new().unwrap());
        let (tx, _rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        let spec = RunPipeSpec {
            job_id: "ut_pipe".into(),
            node_id: "pipe_echo".into(),
            producer: PipeStageSpec {
                tool: ToolKind::Ffmpeg,
                program: PathBuf::from("cmd.exe"),
                args: vec!["/C".into(), "echo hello_nexusmuxer".into()],
                working_dir: None,
            },
            consumer: PipeStageSpec {
                tool: ToolKind::DoviTool,
                program: PathBuf::from("findstr.exe"),
                args: vec!["hello_nexusmuxer".into()],
                working_dir: None,
            },
            priority: ProcessPriority::BelowNormal,
            duration_hint_ms: None,
        };

        let res = run_supervised_pipe(spec, jo, tx, cancel_rx)
            .await
            .expect("Pipe streaming between two Windows processes should succeed");
        assert!(res.elapsed_ms < 10_000);
    }

    #[test]
    fn enriches_ffmpeg_nvenc_api_mismatch_tail_with_hint() {
        let raw = "[hevc_nvenc] Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0".to_string();
        let enriched = enrich_failure_tail(ToolKind::Ffmpeg, raw.clone());
        assert!(enriched.contains(&raw));
        assert!(enriched.contains("NVEncC64"));
        assert_eq!(enrich_failure_tail(ToolKind::NvEncC, raw.clone()), raw);
    }

    #[test]
    fn parses_rich_ffmpeg_rigaya_and_vspipe_telemetry() {
        let ff = parse_progress_metrics(
            ToolKind::Ffmpeg,
            "frame= 12450 fps= 14.2 q=28.0 size=  145920kB time=00:08:39.20 bitrate=2302.1kbits/s speed=0.59x",
            Some(6_130_000),
        )
        .expect("ffmpeg metrics");
        assert!((ff.percent - 8.4698).abs() < 0.05);
        assert_eq!(ff.telemetry.current_frame, Some(12450));
        assert_eq!(ff.telemetry.fps, Some(14.2));
        assert_eq!(ff.telemetry.quality, Some(28.0));
        assert_eq!(ff.telemetry.speed, Some(0.59));
        assert_eq!(ff.telemetry.bitrate_kbps, Some(2302.1));
        assert_eq!(ff.telemetry.output_size_bytes, Some(145_920_000));
        assert!(ff.telemetry.est_output_size_bytes.unwrap_or(0) > 1_000_000_000);
        assert!(ff.telemetry.total_frames.unwrap_or(0) > 100_000);
        assert_eq!(ff.telemetry.processed_ms, Some(519_200));
        assert_eq!(ff.telemetry.total_ms, Some(6_130_000));

        let nv = parse_progress_metrics(
            ToolKind::NvEncC,
            "[63.4%] 45120 frames: 210.45 fps, 14820 kb/s, remain 0:04:12, est out size 4120.5MB",
            None,
        )
        .expect("nvencc metrics");
        assert_eq!(nv.percent, 63.4);
        assert_eq!(nv.telemetry.current_frame, Some(45120));
        assert_eq!(nv.telemetry.fps, Some(210.45));
        assert_eq!(nv.telemetry.bitrate_kbps, Some(14820.0));
        assert_eq!(nv.parsed_eta_seconds, Some(252));
        assert!(nv.telemetry.est_output_size_bytes.unwrap_or(0) > 4_000_000_000);

        let vs = parse_progress_metrics(
            ToolKind::VsPipe,
            "Frame: 500/2000 (42.50 fps)",
            None,
        )
        .expect("vspipe metrics");
        assert_eq!(vs.percent, 25.0);
        assert_eq!(vs.telemetry.current_frame, Some(500));
        assert_eq!(vs.telemetry.total_frames, Some(2000));
        assert_eq!(vs.telemetry.fps, Some(42.5));
    }
}
