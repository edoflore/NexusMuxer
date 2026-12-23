use nexusmuxer_protocol::{JobEvent, LogLevel, ToolKind};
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
    fn should_emit(&mut self, percent: f32) -> Option<(Option<f32>, Option<u64>)> {
        let clamped = percent.clamp(0.0, 100.0);
        if self.last_percent >= 0.0 && clamped < self.last_percent {
            return None;
        }
        let now = Instant::now();
        let elapsed_since_emit = now.duration_since(self.last_emit);
        let enough_time = elapsed_since_emit.as_millis() >= 250;
        let enough_delta = (clamped - self.last_percent) >= 1.0;

        if self.last_percent < 0.0
            || clamped >= 100.0
            || (enough_time && clamped > self.last_percent)
            || enough_delta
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
            let eta = if clamped > 0.5 && clamped < 100.0 {
                let elapsed = now.duration_since(self.start).as_secs_f64();
                let remaining = elapsed * ((100.0 - clamped as f64) / clamped as f64);
                Some(remaining.round() as u64)
            } else if clamped >= 100.0 {
                Some(0)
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
    if let Some(pct) = parse_progress_percent(tool, line, duration_hint_ms) {
        let emit = {
            let mut guard = progress_state.lock().unwrap_or_else(|e| e.into_inner());
            guard.should_emit(pct)
        };
        if let Some((throughput_mb_s, eta_seconds)) = emit {
            let _ = event_tx.send(JobEvent::NodeProgress {
                job_id: job_id.to_string(),
                node_id: node_id.to_string(),
                percent: pct.clamp(0.0, 100.0),
                throughput_mb_s,
                eta_seconds,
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

/// Extracts progress percentage (0.0..=100.0) from individual tool text output.
pub fn parse_progress_percent(
    tool: ToolKind,
    line: &str,
    duration_hint_ms: Option<u64>,
) -> Option<f32> {
    match tool {
        ToolKind::MkvMerge | ToolKind::MkvExtract => {
            let idx = line.find("Progress:")?;
            let after = line[idx + "Progress:".len()..].trim();
            let pct_str = after.strip_suffix('%')?.trim();
            pct_str.parse::<f32>().ok()
        }
        ToolKind::Ffmpeg => {
            let total_ms = duration_hint_ms? as f64;
            if total_ms <= 0.0 {
                return None;
            }
            if let Some(rest) = line.strip_prefix("out_time_us=") {
                let us = rest.trim().parse::<f64>().ok()?;
                return Some(((us / 1000.0) / total_ms * 100.0) as f32);
            }
            let idx = line.find("time=")?;
            let after = &line[idx + 5..];
            let token = after.split_whitespace().next()?;
            let current_ms = parse_hms_to_ms(token)?;
            Some((current_ms / total_ms * 100.0) as f32)
        }
        ToolKind::Mp4Box => {
            let start = line.rfind('(')?;
            let end = line[start..].find("/100)")?;
            let num_str = line[start + 1..start + end].trim();
            num_str.parse::<f32>().ok()
        }
        ToolKind::TsMuxer => {
            let idx = line.find("% complete")?;
            let before = line[..idx].trim();
            let token = before.split_whitespace().last()?;
            token.parse::<f32>().ok()
        }
        ToolKind::NvEncC | ToolKind::QsvEncC | ToolKind::VceEncC => {
            let open = line.find('[')?;
            let close = line[open..].find("%]")?;
            let num_str = line[open + 1..open + close].trim();
            num_str.parse::<f32>().ok()
        }
        ToolKind::VsPipe => {
            // Format: "Frame: 1234/172800 (42.50 fps)"
            let idx = line.find("Frame:")?;
            let after = line[idx + "Frame:".len()..].trim();
            let ratio = after.split_whitespace().next()?;
            let (cur, tot) = ratio.split_once('/')?;
            let cur_f = cur.trim().parse::<f64>().ok()?;
            let tot_f = tot.trim().parse::<f64>().ok()?;
            if tot_f > 0.0 {
                Some(((cur_f / tot_f) * 100.0).clamp(0.0, 100.0) as f32)
            } else {
                None
            }
        }
        ToolKind::DoviTool | ToolKind::Hdr10PlusTool | ToolKind::SubtitleEdit => {
            let pct_idx = line.find('%')?;
            let before = line[..pct_idx].trim();
            let token = before
                .rsplit(|c: char| !(c.is_ascii_digit() || c == '.'))
                .next()?;
            if token.is_empty() {
                None
            } else {
                let v = token.parse::<f32>().ok()?;
                (0.0..=100.0).contains(&v).then_some(v)
            }
        }
        _ => None,
    }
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
}
