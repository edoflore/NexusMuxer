use crate::inspector::{InspectError, MediaGraphCache, MediaInspector};
use crate::toolchain::{apply_tool_runtime_env, ToolchainManager};
use dolby_vision::rpu::dovi_rpu::DoviRpu;
use dolby_vision::rpu::extension_metadata::blocks::{
    ExtMetadataBlock, ExtMetadataBlockLevel2, ExtMetadataBlockLevel8,
};
use dolby_vision::rpu::extension_metadata::{
    DmData, MasteringDisplayPrimaries, WithExtMetadataBlocks,
};
use dolby_vision::rpu::rpu_data_header::RpuDataHeader;
use dolby_vision::rpu::rpu_data_mapping::{DoviMappingMethod, RpuDataMapping};
use dolby_vision::rpu::utils::parse_rpu_file;
use dolby_vision::rpu::ConversionMode;
use nexusmuxer_protocol::{
    DolbyVisionRpuStats, DvFelAnalysis, DynamicHdrPlotExportResult, DynamicHdrPlotKind,
    DynamicHdrStats, EnhancementLayerType, FakeDvAssessment, FakeDvVerdict, FelClassification,
    FelRecommendedAction, FelSamplePoint, Hdr10PlusPlotPoint, Hdr10PlusStats, L1PlotPoint,
    L1SummaryStats, L5ActiveAreaSummary, L6StaticMetadataEntry, MediaGraph, RpuCompactSummary,
    RpuEditResult, RpuStudioEditSpec, ToolKind, TrackDetails, TrackKind, TrimAggregateSummary,
    TrimChannelStats, TrimPlotPoint,
};
use nexusmuxer_win32::{
    disable_process_power_throttling, set_process_priority, ProcessPriority, Win32JobObject,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Semaphore;

/// Real-time progress snapshot emitted during long-running HDR/RPU analysis operations.
#[derive(Debug, Clone)]
pub struct HdrProgressUpdate {
    pub stage: String,
    pub message: String,
    pub percent: Option<f32>,
    pub throughput_mb_s: Option<f32>,
    pub eta_seconds: Option<u64>,
}

/// Optional thread-safe callback receiving live `HdrProgressUpdate` snapshots.
pub type HdrProgressCallback = Arc<dyn Fn(HdrProgressUpdate) + Send + Sync>;

fn emit_progress(
    cb: Option<&HdrProgressCallback>,
    stage: &str,
    message: impl Into<String>,
    percent: Option<f32>,
    throughput_mb_s: Option<f32>,
    eta_seconds: Option<u64>,
) {
    if let Some(f) = cb {
        f(HdrProgressUpdate {
            stage: stage.to_string(),
            message: message.into(),
            percent: percent.map(|p| p.clamp(0.0, 100.0)),
            throughput_mb_s,
            eta_seconds,
        });
    }
}

const DEFAULT_MAX_PLOT_POINTS: usize = 360;
const FEL_PEAK_EXCESS_THRESHOLD_NITS: f64 = 50.0;
const FEL_DEFAULT_BL_PEAK_NITS: f64 = 1000.0;
const QUICK_SCAN_SAMPLE_COUNT: usize = 10;
const QUICK_SCAN_CONCURRENCY: usize = 3;
const MAX_HDR_CACHE_FILES: usize = 6;
const STALE_PART_FILE_MAX_AGE: Duration = Duration::from_secs(3600);
/// 8 MiB kernel buffer for direct Win32 OS pipe (`ffmpeg -> dovi_tool / hdr10plus_tool`).
const HDR_OS_PIPE_BUFFER_BYTES: u32 = 8 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum HdrAnalysisError {
    #[error("Input file not found: {0}")]
    InputNotFound(PathBuf),

    #[error("Required tool missing: {0:?}")]
    MissingTool(ToolKind),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Failed to parse JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Failed to inspect media container: {0}")]
    ProbeFailed(String),

    #[error("Failed to parse Dolby Vision RPU: {0}")]
    RpuParseFailed(String),

    #[error("External tool {tool:?} failed (exit code {code:?}): {detail}")]
    ToolFailed {
        tool: ToolKind,
        code: Option<i32>,
        detail: String,
    },

    #[error("Unsupported input for requested operation: {0}")]
    UnsupportedInput(String),

    #[error("Invalid edit specification: {0}")]
    InvalidSpec(String),

    #[error("Analysis cancelled by user")]
    Cancelled,
}

fn is_cancelled(cancel: Option<&tokio::sync::watch::Receiver<bool>>) -> bool {
    cancel.is_some_and(|rx| *rx.borrow())
}

async fn wait_cancelled(cancel: &mut Option<tokio::sync::watch::Receiver<bool>>) {
    match cancel {
        Some(rx) => loop {
            if *rx.borrow() {
                return;
            }
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        },
        None => std::future::pending::<()>().await,
    }
}

struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn hdr_cache_dir() -> PathBuf {
    std::env::temp_dir().join("nexmux_hdr_cache")
}

fn fnv1a_64(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn cache_fingerprint_hex(path: &Path, kind: &str) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let norm = canon
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();

    let mut h1 = 0xcbf29ce484222325u64;
    let mut h2 = 0x84222325cbf29ce4u64;
    for chunk in [
        kind.as_bytes(),
        &[0x1f],
        norm.as_bytes(),
        &size.to_le_bytes(),
        &mtime_nanos.to_le_bytes(),
    ] {
        h1 = fnv1a_64(h1, chunk);
        h2 = fnv1a_64(h2, chunk);
    }
    Some(format!("{h1:016x}{h2:016x}"))
}

fn cached_artifact_if_present(input_path: &Path, kind: &str, ext: &str) -> Option<PathBuf> {
    let fp = cache_fingerprint_hex(input_path, kind)?;
    let candidate = hdr_cache_dir().join(format!("{fp}_{kind}.{ext}"));
    if candidate.is_file() && std::fs::metadata(&candidate).is_ok_and(|m| m.len() > 0) {
        Some(candidate)
    } else {
        None
    }
}

fn prune_hdr_cache_dir(dir: &Path, keep_newest: usize, protect: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut finalized: Vec<(SystemTime, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if path == protect || !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.contains(".part.") {
            if now
                .duration_since(modified)
                .is_ok_and(|age| age > STALE_PART_FILE_MAX_AGE)
            {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        finalized.push((modified, path));
    }

    finalized.sort_by(|a, b| b.0.cmp(&a.0));
    let keep_other = keep_newest.saturating_sub(1);
    for (_, old_path) in finalized.into_iter().skip(keep_other) {
        let _ = std::fs::remove_file(&old_path);
    }
}

async fn get_or_extract_rpu_cached(
    input_path: &Path,
    tools: &HashMap<ToolKind, PathBuf>,
    total_duration_sec: Option<f64>,
    progress_cb: Option<&HdrProgressCallback>,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<PathBuf, HdrAnalysisError> {
    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }
    if is_rpu_bin_file(input_path) {
        return Ok(input_path.to_path_buf());
    }

    let Some(fp) = cache_fingerprint_hex(input_path, "rpu") else {
        let dir = hdr_cache_dir();
        std::fs::create_dir_all(&dir)?;
        let out = dir.join(format!("uncached_{}_rpu.bin", uuid::Uuid::new_v4().simple()));
        extract_rpu_to_file(
            input_path,
            &out,
            None,
            None,
            tools,
            total_duration_sec,
            progress_cb,
            cancel,
        )
        .await?;
        return Ok(out);
    };

    let cache_dir = hdr_cache_dir();
    let cache_path = cache_dir.join(format!("{fp}_rpu.bin"));
    if cache_path.is_file() && std::fs::metadata(&cache_path).is_ok_and(|m| m.len() > 0) {
        emit_progress(
            progress_cb,
            "extracting_rpu",
            "Using cached Dolby Vision RPU...",
            Some(100.0),
            None,
            None,
        );
        return Ok(cache_path);
    }

    std::fs::create_dir_all(&cache_dir)?;
    let part_path = cache_dir.join(format!("{fp}_rpu.part.{}.bin", uuid::Uuid::new_v4().simple()));
    emit_progress(
        progress_cb,
        "extracting_rpu",
        "Extracting Dolby Vision RPU...",
        Some(0.0),
        None,
        None,
    );
    if let Err(err) = extract_rpu_to_file(
        input_path,
        &part_path,
        None,
        None,
        tools,
        total_duration_sec,
        progress_cb,
        cancel,
    )
    .await
    {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    if !part_path.is_file() || std::fs::metadata(&part_path).is_ok_and(|m| m.len() == 0) {
        let _ = std::fs::remove_file(&part_path);
        return Err(HdrAnalysisError::RpuParseFailed(
            "No Dolby Vision RPU data found in source.".into(),
        ));
    }

    if std::fs::rename(&part_path, &cache_path).is_err() {
        if cache_path.is_file() && std::fs::metadata(&cache_path).is_ok_and(|m| m.len() > 0) {
            let _ = std::fs::remove_file(&part_path);
        } else {
            atomic_commit_file(&part_path, &cache_path)?;
        }
    }
    prune_hdr_cache_dir(&cache_dir, MAX_HDR_CACHE_FILES, &cache_path);
    Ok(cache_path)
}

async fn get_or_extract_hdr10plus_cached(
    input_path: &Path,
    tools: &HashMap<ToolKind, PathBuf>,
    total_duration_sec: Option<f64>,
    progress_cb: Option<&HdrProgressCallback>,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<PathBuf, HdrAnalysisError> {
    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }
    if is_hdr10plus_json_file(input_path) {
        return Ok(input_path.to_path_buf());
    }

    let Some(fp) = cache_fingerprint_hex(input_path, "hdr10plus") else {
        let dir = hdr_cache_dir();
        std::fs::create_dir_all(&dir)?;
        let out = dir.join(format!(
            "uncached_{}_hdr10plus.json",
            uuid::Uuid::new_v4().simple()
        ));
        extract_hdr10plus_to_file(
            input_path,
            &out,
            tools,
            total_duration_sec,
            progress_cb,
            cancel,
        )
        .await?;
        return Ok(out);
    };

    let cache_dir = hdr_cache_dir();
    let cache_path = cache_dir.join(format!("{fp}_hdr10plus.json"));
    if cache_path.is_file() && std::fs::metadata(&cache_path).is_ok_and(|m| m.len() > 0) {
        emit_progress(
            progress_cb,
            "extracting_hdr10plus",
            "Using cached HDR10+ metadata...",
            Some(100.0),
            None,
            None,
        );
        return Ok(cache_path);
    }

    std::fs::create_dir_all(&cache_dir)?;
    let part_path = cache_dir.join(format!(
        "{fp}_hdr10plus.part.{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    emit_progress(
        progress_cb,
        "extracting_hdr10plus",
        "Extracting HDR10+ metadata...",
        Some(0.0),
        None,
        None,
    );
    if let Err(err) = extract_hdr10plus_to_file(
        input_path,
        &part_path,
        tools,
        total_duration_sec,
        progress_cb,
        cancel,
    )
    .await
    {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    if !part_path.is_file() || std::fs::metadata(&part_path).is_ok_and(|m| m.len() == 0) {
        let _ = std::fs::remove_file(&part_path);
        return Err(HdrAnalysisError::UnsupportedInput(
            "No HDR10+ metadata found in source.".into(),
        ));
    }

    if std::fs::rename(&part_path, &cache_path).is_err() {
        if cache_path.is_file() && std::fs::metadata(&cache_path).is_ok_and(|m| m.len() > 0) {
            let _ = std::fs::remove_file(&part_path);
        } else {
            atomic_commit_file(&part_path, &cache_path)?;
        }
    }
    prune_hdr_cache_dir(&cache_dir, MAX_HDR_CACHE_FILES, &cache_path);
    Ok(cache_path)
}

/// Converts a 12-bit SMPTE ST 2084 PQ code value (0..=4095) into linear luminance in nits (cd/m^2).
pub fn pq_12bit_to_nits(pq: u16) -> f64 {
    let normalized = (pq.min(4095) as f64) / 4095.0;
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 4096.0 * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 4096.0 * 32.0;
    let c3 = 2392.0 / 4096.0 * 32.0;

    let p = normalized.powf(1.0 / m2);
    let num = (p - c1).max(0.0);
    let den = (c2 - c3 * p).max(1e-12);
    (num / den).powf(1.0 / m1) * 10000.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn is_rpu_bin_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("bin") || e.eq_ignore_ascii_case("rpu"))
}

fn is_hdr10plus_json_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
}

fn is_raw_hevc_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            e.eq_ignore_ascii_case("hevc")
                || e.eq_ignore_ascii_case("h265")
                || e.eq_ignore_ascii_case("265")
        })
}

fn atomic_commit_file(part_path: &Path, final_path: &Path) -> Result<(), std::io::Error> {
    if let Some(parent) = final_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    if final_path.exists() {
        let _ = std::fs::remove_file(final_path);
    }
    std::fs::rename(part_path, final_path)
}

fn part_path_for(final_path: &Path, fallback_ext: &str) -> PathBuf {
    let ext = final_path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_ext);
    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{stem}.part.{ext}"))
}

fn build_hidden_command(program: &Path, tool: ToolKind) -> Command {
    let mut cmd = Command::new(program);
    apply_tool_runtime_env(&mut cmd, tool, program, None);
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);
    cmd
}

fn attach_analysis_child_controls(pid: Option<u32>, job: Option<&Win32JobObject>) {
    if let Some(pid) = pid {
        if let Some(j) = job {
            let _ = j.assign_pid(pid);
        }
        let _ = set_process_priority(pid, ProcessPriority::BelowNormal);
        let _ = disable_process_power_throttling(pid);
    }
}

async fn inspect_container_metadata(
    path: &Path,
    tools: &HashMap<ToolKind, PathBuf>,
    graph_cache: Option<&MediaGraphCache>,
) -> Result<MediaGraph, InspectError> {
    let inspector = MediaInspector::new(tools.clone());
    match graph_cache {
        Some(cache) => inspector.inspect_cached(path, cache).await,
        None => inspector.inspect(path).await,
    }
}

async fn run_tool_capture(
    program: &Path,
    tool: ToolKind,
    args: &[String],
    working_dir: Option<&Path>,
) -> Result<String, HdrAnalysisError> {
    run_tool_capture_cancellable(program, tool, args, working_dir, None).await
}

async fn run_tool_capture_cancellable(
    program: &Path,
    tool: ToolKind,
    args: &[String],
    working_dir: Option<&Path>,
    mut cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<String, HdrAnalysisError> {
    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }
    let mut cmd = build_hidden_command(program, tool);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }
    let job = Win32JobObject::new().ok();
    let mut child = cmd.spawn()?;
    attach_analysis_child_controls(child.id(), job.as_ref());

    let mut stdout_r = child.stdout.take();
    let mut stderr_r = child.stderr.take();
    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_r {
            let _ = r.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).to_string()
    });
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_r {
            let _ = r.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).to_string()
    });

    let status = tokio::select! {
        res = child.wait() => res?,
        _ = wait_cancelled(&mut cancel) => {
            let _ = child.kill().await;
            drop(job);
            let _ = child.wait().await;
            out_task.abort();
            err_task.abort();
            return Err(HdrAnalysisError::Cancelled);
        }
    };
    drop(job);
    let stdout = out_task.await.unwrap_or_default();
    let stderr = err_task.await.unwrap_or_default();
    if !status.success() {
        let detail = if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        };
        return Err(HdrAnalysisError::ToolFailed {
            tool,
            code: status.code(),
            detail,
        });
    }
    Ok(if stdout.trim().is_empty() {
        stderr
    } else {
        stdout
    })
}

#[derive(Default)]
struct FfmpegProgressTracker {
    out_time_us: Option<u64>,
    total_size: Option<u64>,
    speed: Option<String>,
}

fn is_ffmpeg_progress_kv(line: &str) -> Option<(&str, &str)> {
    let (k, v) = line.split_once('=')?;
    match k.trim() {
        "frame" | "fps" | "stream_0_0_q" | "bitrate" | "total_size" | "out_time_us"
        | "out_time_ms" | "out_time" | "dup_frames" | "drop_frames" | "speed" | "progress" => {
            Some((k.trim(), v.trim()))
        }
        _ => None,
    }
}

async fn read_ffmpeg_stderr_with_progress(
    stderr: Option<tokio::process::ChildStderr>,
    total_duration_sec: Option<f64>,
    stage: &str,
    label: &str,
    progress_cb: Option<HdrProgressCallback>,
) -> String {
    let Some(r) = stderr else {
        return String::new();
    };
    let mut lines = BufReader::new(r).lines();
    let mut err_lines = Vec::new();
    let mut tracker = FfmpegProgressTracker::default();
    let started = Instant::now();

    while let Ok(Some(line)) = lines.next_line().await {
        if let Some((k, v)) = is_ffmpeg_progress_kv(&line) {
            match k {
                "out_time_us" => {
                    if let Ok(us) = v.parse::<u64>() {
                        tracker.out_time_us = Some(us);
                    }
                }
                "out_time_ms" => {
                    if tracker.out_time_us.is_none() {
                        if let Ok(us) = v.parse::<u64>() {
                            // ffmpeg actually emits microseconds in out_time_ms
                            tracker.out_time_us = Some(us);
                        }
                    }
                }
                "total_size" => {
                    if let Ok(sz) = v.parse::<u64>() {
                        tracker.total_size = Some(sz);
                    }
                }
                "speed" => {
                    if v != "N/A" && !v.is_empty() {
                        tracker.speed = Some(v.to_string());
                    }
                }
                "progress" => {
                    let elapsed_sec = started.elapsed().as_secs_f64().max(0.05);
                    let out_sec = tracker.out_time_us.map(|us| us as f64 / 1_000_000.0);
                    let percent = match (out_sec, total_duration_sec) {
                        (Some(o), Some(tot)) if tot > 0.0 => {
                            let pct = (o / tot * 100.0) as f32;
                            Some(if v == "end" {
                                100.0
                            } else {
                                pct.clamp(0.0, 99.9)
                            })
                        }
                        _ if v == "end" => Some(100.0),
                        _ => None,
                    };
                    let throughput_mb_s = tracker
                        .total_size
                        .map(|bytes| ((bytes as f64 / elapsed_sec) / 1_000_000.0) as f32);
                    let eta_seconds = match (out_sec, total_duration_sec) {
                        (Some(o), Some(tot)) if o > 1.0 && tot > o && v != "end" => {
                            let rate = o / elapsed_sec;
                            if rate > 0.0 {
                                Some(((tot - o) / rate).round() as u64)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    let msg = match (out_sec, total_duration_sec, tracker.speed.as_deref()) {
                        (Some(o), Some(tot), Some(sp)) if tot > 0.0 => {
                            format!("{label} ({o:.0}s / {tot:.0}s, {sp})")
                        }
                        (Some(o), _, Some(sp)) => format!("{label} ({o:.0}s, {sp})"),
                        (Some(o), _, None) => format!("{label} ({o:.0}s)"),
                        _ => label.to_string(),
                    };
                    emit_progress(
                        progress_cb.as_ref(),
                        stage,
                        msg,
                        percent,
                        throughput_mb_s,
                        eta_seconds,
                    );
                }
                _ => {}
            }
        } else if !line.trim().is_empty() {
            err_lines.push(line);
        }
    }
    err_lines.join("\n")
}

/// Runs `producer | consumer` via a Win32 OS pipe (or fallback userspace pump) with `CREATE_NO_WINDOW`.
async fn run_piped_extract(
    producer_bin: &Path,
    producer_tool: ToolKind,
    producer_args: &[String],
    consumer_bin: &Path,
    consumer_tool: ToolKind,
    consumer_args: &[String],
    progress_ctx: Option<(&str, &str, Option<f64>, Option<&HdrProgressCallback>)>,
    mut cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<(), HdrAnalysisError> {
    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }
    #[cfg(windows)]
    let pipe = nexusmuxer_win32::create_large_pipe(HDR_OS_PIPE_BUFFER_BYTES).ok();
    #[cfg(not(windows))]
    let pipe: Option<(Stdio, Stdio)> = None;

    let stage_owned = progress_ctx.map(|c| c.0.to_string());
    let label_owned = progress_ctx.map(|c| c.1.to_string());
    let dur_opt = progress_ctx.and_then(|c| c.2);
    let cb_owned = progress_ctx.and_then(|c| c.3.cloned());
    let track_ffmpeg = producer_tool == ToolKind::Ffmpeg && cb_owned.is_some();

    if let Some((read_end, write_end)) = pipe {
        let mut prod_cmd = build_hidden_command(producer_bin, producer_tool);
        prod_cmd
            .args(producer_args)
            .stdin(Stdio::null())
            .stdout(write_end)
            .stderr(Stdio::piped());

        let mut cons_cmd = build_hidden_command(consumer_bin, consumer_tool);
        cons_cmd
            .args(consumer_args)
            .stdin(read_end)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let job = Win32JobObject::new().ok();
        let mut prod = prod_cmd.spawn()?;
        drop(prod_cmd);
        attach_analysis_child_controls(prod.id(), job.as_ref());
        let mut cons = match cons_cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                drop(cons_cmd);
                let _ = prod.kill().await;
                let _ = prod.wait().await;
                return Err(e.into());
            }
        };
        drop(cons_cmd);
        attach_analysis_child_controls(cons.id(), job.as_ref());

        let mut prod_err = prod.stderr.take();
        let mut cons_err = cons.stderr.take();

        let p_err_task = if track_ffmpeg {
            let st = stage_owned.unwrap_or_default();
            let lb = label_owned.unwrap_or_default();
            tokio::spawn(async move {
                read_ffmpeg_stderr_with_progress(prod_err, dur_opt, &st, &lb, cb_owned).await
            })
        } else {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(ref mut r) = prod_err {
                    let _ = r.read_to_end(&mut buf).await;
                }
                String::from_utf8_lossy(&buf).to_string()
            })
        };
        let c_err_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(ref mut r) = cons_err {
                let _ = r.read_to_end(&mut buf).await;
            }
            String::from_utf8_lossy(&buf).to_string()
        });

        let (p_status, c_status) = tokio::select! {
            pair = async { tokio::join!(prod.wait(), cons.wait()) } => pair,
            _ = wait_cancelled(&mut cancel) => {
                let _ = prod.kill().await;
                let _ = cons.kill().await;
                drop(job);
                let _ = tokio::join!(prod.wait(), cons.wait());
                p_err_task.abort();
                c_err_task.abort();
                return Err(HdrAnalysisError::Cancelled);
            }
        };
        drop(job);
        let p_stderr = p_err_task.await.unwrap_or_default();
        let c_stderr = c_err_task.await.unwrap_or_default();

        let p_status = p_status?;
        let c_status = c_status?;

        if !c_status.success() {
            return Err(HdrAnalysisError::ToolFailed {
                tool: consumer_tool,
                code: c_status.code(),
                detail: c_stderr.trim().to_string(),
            });
        }
        if !p_status.success() {
            return Err(HdrAnalysisError::ToolFailed {
                tool: producer_tool,
                code: p_status.code(),
                detail: p_stderr.trim().to_string(),
            });
        }
        return Ok(());
    }

    // Fallback userspace pipe (used on non-Windows or if large pipe creation fails)
    use tokio::io::AsyncWriteExt;
    let mut prod_cmd = build_hidden_command(producer_bin, producer_tool);
    prod_cmd
        .args(producer_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut cons_cmd = build_hidden_command(consumer_bin, consumer_tool);
    cons_cmd
        .args(consumer_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let job = Win32JobObject::new().ok();
    let mut prod = prod_cmd.spawn()?;
    attach_analysis_child_controls(prod.id(), job.as_ref());
    let mut cons = match cons_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = prod.kill().await;
            let _ = prod.wait().await;
            return Err(e.into());
        }
    };
    attach_analysis_child_controls(cons.id(), job.as_ref());

    let mut prod_out = prod.stdout.take().expect("producer stdout piped");
    let mut cons_in = cons.stdin.take().expect("consumer stdin piped");
    let pump = tokio::spawn(async move {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = prod_out.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            cons_in.write_all(&buf[..n]).await?;
        }
        let _ = cons_in.shutdown().await;
        Ok::<(), std::io::Error>(())
    });

    let mut prod_err = prod.stderr.take();
    let mut cons_err = cons.stderr.take();
    let p_err_task = if track_ffmpeg {
        let st = stage_owned.unwrap_or_default();
        let lb = label_owned.unwrap_or_default();
        tokio::spawn(async move {
            read_ffmpeg_stderr_with_progress(prod_err, dur_opt, &st, &lb, cb_owned).await
        })
    } else {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(ref mut r) = prod_err {
                let _ = r.read_to_end(&mut buf).await;
            }
            String::from_utf8_lossy(&buf).to_string()
        })
    };
    let c_err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut r) = cons_err {
            let _ = r.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).to_string()
    });

    let (p_status, c_status) = tokio::select! {
        pair = async { tokio::join!(prod.wait(), cons.wait()) } => pair,
        _ = wait_cancelled(&mut cancel) => {
            let _ = prod.kill().await;
            let _ = cons.kill().await;
            drop(job);
            let _ = tokio::join!(prod.wait(), cons.wait());
            pump.abort();
            p_err_task.abort();
            c_err_task.abort();
            return Err(HdrAnalysisError::Cancelled);
        }
    };
    drop(job);
    let _ = pump.await;
    let p_stderr = p_err_task.await.unwrap_or_default();
    let c_stderr = c_err_task.await.unwrap_or_default();

    let p_status = p_status?;
    let c_status = c_status?;
    if !c_status.success() {
        return Err(HdrAnalysisError::ToolFailed {
            tool: consumer_tool,
            code: c_status.code(),
            detail: c_stderr.trim().to_string(),
        });
    }
    if !p_status.success() {
        return Err(HdrAnalysisError::ToolFailed {
            tool: producer_tool,
            code: p_status.code(),
            detail: p_stderr.trim().to_string(),
        });
    }
    Ok(())
}

async fn extract_rpu_to_file(
    input_path: &Path,
    out_rpu: &Path,
    seek_sec: Option<f64>,
    duration_sec: Option<f64>,
    tools: &HashMap<ToolKind, PathBuf>,
    total_duration_sec: Option<f64>,
    progress_cb: Option<&HdrProgressCallback>,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<(), HdrAnalysisError> {
    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }
    let dovi = tools
        .get(&ToolKind::DoviTool)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::DoviTool))?;

    if is_raw_hevc_file(input_path) && seek_sec.is_none() && duration_sec.is_none() {
        emit_progress(
            progress_cb,
            "extracting_rpu",
            "Extracting Dolby Vision RPU from raw HEVC stream...",
            None,
            None,
            None,
        );
        let args = vec![
            "extract-rpu".to_string(),
            input_path.to_string_lossy().to_string(),
            "-o".to_string(),
            out_rpu.to_string_lossy().to_string(),
        ];
        run_tool_capture_cancellable(dovi, ToolKind::DoviTool, &args, None, cancel).await?;
        return Ok(());
    }

    let ffmpeg = tools
        .get(&ToolKind::Ffmpeg)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::Ffmpeg))?;

    let mut ff_args = vec!["-hide_banner".to_string(), "-loglevel".to_string(), "error".to_string()];
    if progress_cb.is_some() {
        ff_args.push("-progress".to_string());
        ff_args.push("pipe:2".to_string());
        ff_args.push("-stats_period".to_string());
        ff_args.push("0.5".to_string());
    }
    if let Some(ss) = seek_sec {
        ff_args.push("-ss".to_string());
        ff_args.push(format!("{ss:.3}"));
    }
    ff_args.push("-i".to_string());
    ff_args.push(input_path.to_string_lossy().to_string());
    if let Some(dur) = duration_sec {
        ff_args.push("-t".to_string());
        ff_args.push(format!("{dur:.3}"));
    }
    ff_args.extend([
        "-map".to_string(),
        "0:v:0".to_string(),
        "-c:v".to_string(),
        "copy".to_string(),
        "-bsf:v".to_string(),
        "hevc_mp4toannexb".to_string(),
        "-f".to_string(),
        "hevc".to_string(),
        "pipe:1".to_string(),
    ]);

    let dovi_args = vec![
        "extract-rpu".to_string(),
        "-".to_string(),
        "-o".to_string(),
        out_rpu.to_string_lossy().to_string(),
    ];

    let progress_ctx = progress_cb.map(|cb| {
        (
            "extracting_rpu",
            "Extracting Dolby Vision RPU",
            total_duration_sec.or(duration_sec),
            Some(cb),
        )
    });

    run_piped_extract(
        ffmpeg,
        ToolKind::Ffmpeg,
        &ff_args,
        dovi,
        ToolKind::DoviTool,
        &dovi_args,
        progress_ctx,
        cancel,
    )
    .await
}

async fn extract_hdr10plus_to_file(
    input_path: &Path,
    out_json: &Path,
    tools: &HashMap<ToolKind, PathBuf>,
    total_duration_sec: Option<f64>,
    progress_cb: Option<&HdrProgressCallback>,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<(), HdrAnalysisError> {
    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }
    let hdr_tool = tools
        .get(&ToolKind::Hdr10PlusTool)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::Hdr10PlusTool))?;

    if is_raw_hevc_file(input_path) {
        emit_progress(
            progress_cb,
            "extracting_hdr10plus",
            "Extracting HDR10+ metadata from raw HEVC stream...",
            None,
            None,
            None,
        );
        let args = vec![
            "extract".to_string(),
            input_path.to_string_lossy().to_string(),
            "-o".to_string(),
            out_json.to_string_lossy().to_string(),
        ];
        run_tool_capture_cancellable(hdr_tool, ToolKind::Hdr10PlusTool, &args, None, cancel).await?;
        return Ok(());
    }

    let ffmpeg = tools
        .get(&ToolKind::Ffmpeg)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::Ffmpeg))?;

    let mut ff_args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
    ];
    if progress_cb.is_some() {
        ff_args.push("-progress".to_string());
        ff_args.push("pipe:2".to_string());
        ff_args.push("-stats_period".to_string());
        ff_args.push("0.5".to_string());
    }
    ff_args.extend([
        "-i".to_string(),
        input_path.to_string_lossy().to_string(),
        "-map".to_string(),
        "0:v:0".to_string(),
        "-c:v".to_string(),
        "copy".to_string(),
        "-bsf:v".to_string(),
        "hevc_mp4toannexb".to_string(),
        "-f".to_string(),
        "hevc".to_string(),
        "pipe:1".to_string(),
    ]);

    let tool_args = vec![
        "extract".to_string(),
        "-".to_string(),
        "-o".to_string(),
        out_json.to_string_lossy().to_string(),
    ];

    let progress_ctx = progress_cb.map(|cb| {
        (
            "extracting_hdr10plus",
            "Extracting HDR10+ dynamic metadata",
            total_duration_sec,
            Some(cb),
        )
    });

    run_piped_extract(
        ffmpeg,
        ToolKind::Ffmpeg,
        &ff_args,
        hdr_tool,
        ToolKind::Hdr10PlusTool,
        &tool_args,
        progress_ctx,
        cancel,
    )
    .await
}

fn format_l9_primary(index: u8) -> String {
    if index == 255 {
        "Custom".to_string()
    } else {
        MasteringDisplayPrimaries::from(index).to_string()
    }
}

fn snap_dovi_plot_target_nits(nits: u32) -> u32 {
    const ALLOWED: &[u32] = &[100, 300, 600, 1000, 2000, 4000];
    ALLOWED
        .iter()
        .copied()
        .min_by_key(|&candidate| candidate.abs_diff(nits))
        .unwrap_or(100)
}

fn mapping_flags(mapping: Option<&RpuDataMapping>, header: &RpuDataHeader) -> (bool, bool, bool) {
    let Some(m) = mapping else {
        return (false, false, false);
    };

    let mut has_non_identity = false;
    let mut has_mmr = false;

    for (cmp_idx, curve) in m.curves.iter().enumerate() {
        if curve.num_pivots_minus2 > 0 {
            has_non_identity = true;
        }
        match curve.mapping_idc {
            DoviMappingMethod::MMR => {
                if cmp_idx > 0 {
                    has_mmr = true;
                }
                has_non_identity = true;
            }
            DoviMappingMethod::Polynomial => {
                if let Some(poly) = &curve.polynomial {
                    if header.coefficient_data_type == 0 {
                        for coeffs in &poly.poly_coef_int {
                            if coeffs.len() >= 2 {
                                if coeffs[0] != 0 || coeffs[1] != 1 {
                                    has_non_identity = true;
                                }
                                if coeffs.iter().skip(2).any(|&c| c != 0) {
                                    has_non_identity = true;
                                }
                            }
                        }
                        for coeffs in &poly.poly_coef {
                            if coeffs.len() >= 2 {
                                if coeffs[0] != 0 || coeffs[1] != 0 {
                                    has_non_identity = true;
                                }
                                if coeffs.iter().skip(2).any(|&c| c != 0) {
                                    has_non_identity = true;
                                }
                            }
                        }
                    } else if header.coefficient_log2_denom < 63 {
                        let one = 1u64 << header.coefficient_log2_denom;
                        for coeffs in &poly.poly_coef {
                            if coeffs.len() >= 2 {
                                if coeffs[0] != 0 || coeffs[1].abs_diff(one) > 1 {
                                    has_non_identity = true;
                                }
                                if coeffs.iter().skip(2).any(|&c| c != 0) {
                                    has_non_identity = true;
                                }
                            }
                        }
                    }
                }
            }
            DoviMappingMethod::Invalid => {}
        }
    }

    let has_active_nlq = if header.disable_residual_flag {
        false
    } else if let Some(nlq) = &m.nlq {
        nlq.vdr_in_max_int.iter().any(|&v| v > 1)
            || nlq.vdr_in_max.iter().any(|&v| v > 0)
            || nlq.linear_deadzone_slope_int.iter().any(|&v| v != 0)
            || nlq.linear_deadzone_slope.iter().any(|&v| v != 0)
    } else {
        false
    };

    (has_non_identity, has_mmr, has_active_nlq)
}

fn dm_blocks(data: &DmData) -> &[ExtMetadataBlock] {
    match data {
        DmData::V29(v29) => v29.blocks_ref(),
        DmData::V40(v40) => v40.blocks_ref(),
    }
}

fn summarize_compact(rpus: &[DoviRpu]) -> RpuCompactSummary {
    let total_frames = rpus.len();
    if rpus.is_empty() {
        return RpuCompactSummary {
            profile: None,
            el_type: None,
            cm_version: "Unknown".into(),
            total_frames: 0,
            scene_count: 0,
            l5_left: None,
            l5_right: None,
            l5_top: None,
            l5_bottom: None,
            l6_max_dml: None,
            l6_min_dml: None,
            l6_max_cll: None,
            l6_max_fall: None,
            l9_primaries: Vec::new(),
            l11_content_type: None,
            has_l2_trims: false,
            has_l8_trims: false,
        };
    }

    let first = &rpus[0];
    let profile = Some(first.dovi_profile);
    let el_type = first.el_type.as_ref().map(|e| format!("{e:?}"));

    let mut has_cmv40 = false;
    let mut has_l2 = false;
    let mut has_l8 = false;
    let mut scene_count = 0usize;
    let mut l5_counts: HashMap<(u16, u16, u16, u16), usize> = HashMap::new();
    let mut l6_first: Option<(u16, u16, u16, u16)> = None;
    let mut l9_set: BTreeSet<String> = BTreeSet::new();
    let mut l11_first: Option<String> = None;

    for rpu in rpus {
        if let Some(dm) = &rpu.vdr_dm_data {
            if dm.scene_refresh_flag == 1 {
                scene_count += 1;
            }
            if dm.cmv40_metadata.is_some() {
                has_cmv40 = true;
            }
            if let Some(cm29) = &dm.cmv29_metadata {
                for block in dm_blocks(cm29) {
                    match block {
                        ExtMetadataBlock::Level2(_) => has_l2 = true,
                        ExtMetadataBlock::Level5(l5) => {
                            let key = (
                                l5.active_area_left_offset,
                                l5.active_area_right_offset,
                                l5.active_area_top_offset,
                                l5.active_area_bottom_offset,
                            );
                            *l5_counts.entry(key).or_insert(0) += 1;
                        }
                        ExtMetadataBlock::Level6(l6) => {
                            if l6_first.is_none() {
                                l6_first = Some((
                                    l6.max_display_mastering_luminance,
                                    l6.min_display_mastering_luminance,
                                    l6.max_content_light_level,
                                    l6.max_frame_average_light_level,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(cm40) = &dm.cmv40_metadata {
                for block in dm_blocks(cm40) {
                    match block {
                        ExtMetadataBlock::Level8(_) => has_l8 = true,
                        ExtMetadataBlock::Level9(l9) => {
                            l9_set.insert(format_l9_primary(l9.source_primary_index));
                        }
                        ExtMetadataBlock::Level11(l11) => {
                            if l11_first.is_none() {
                                l11_first = Some(format!("content_type={}", l11.content_type));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    if scene_count == 0 && total_frames > 0 {
        scene_count = 1;
    }

    let dom_l5 = l5_counts.into_iter().max_by_key(|(_, c)| *c).map(|(k, _)| k);

    RpuCompactSummary {
        profile,
        el_type,
        cm_version: if has_cmv40 {
            "CMv4.0".into()
        } else {
            "CMv2.9".into()
        },
        total_frames,
        scene_count,
        l5_left: dom_l5.map(|k| k.0),
        l5_right: dom_l5.map(|k| k.1),
        l5_top: dom_l5.map(|k| k.2),
        l5_bottom: dom_l5.map(|k| k.3),
        l6_max_dml: l6_first.map(|k| k.0),
        l6_min_dml: l6_first.map(|k| k.1),
        l6_max_cll: l6_first.map(|k| k.2),
        l6_max_fall: l6_first.map(|k| k.3),
        l9_primaries: l9_set.into_iter().collect(),
        l11_content_type: l11_first,
        has_l2_trims: has_l2,
        has_l8_trims: has_l8,
    }
}

fn channel_stats(values: &[i32]) -> TrimChannelStats {
    if values.is_empty() {
        return TrimChannelStats {
            min: 0,
            max: 0,
            mean: 0.0,
            is_constant: true,
        };
    }
    let min = *values.iter().min().unwrap();
    let max = *values.iter().max().unwrap();
    let sum: i64 = values.iter().map(|&v| v as i64).sum();
    let mean = round2(sum as f64 / values.len() as f64);
    TrimChannelStats {
        min,
        max,
        mean,
        is_constant: min == max,
    }
}

#[derive(Default)]
struct TrimSamples {
    lift: Vec<i32>,
    gain: Vec<i32>,
    gamma: Vec<i32>,
    saturation: Vec<i32>,
    chroma_weight: Vec<i32>,
    ms_weight: Vec<i32>,
    mid_contrast: Vec<i32>,
    clip_trim: Vec<i32>,
    points: Vec<(usize, bool, i32, i32, i32, i32, i32, i32, Option<i32>, Option<i32>)>,
}

fn downsample_trims(
    target_nits: u32,
    samples: &TrimSamples,
    fps: Option<f64>,
    max_points: usize,
) -> (TrimAggregateSummary, Vec<TrimPlotPoint>) {
    let summary = TrimAggregateSummary {
        target_nits,
        sample_count: samples.lift.len(),
        lift: channel_stats(&samples.lift),
        gain: channel_stats(&samples.gain),
        gamma: channel_stats(&samples.gamma),
        saturation: channel_stats(&samples.saturation),
        chroma_weight: channel_stats(&samples.chroma_weight),
        ms_weight: channel_stats(&samples.ms_weight),
        mid_contrast: if samples.mid_contrast.is_empty() {
            None
        } else {
            Some(channel_stats(&samples.mid_contrast))
        },
        clip_trim: if samples.clip_trim.is_empty() {
            None
        } else {
            Some(channel_stats(&samples.clip_trim))
        },
    };

    let n = samples.points.len();
    if n == 0 {
        return (summary, Vec::new());
    }
    let cap = max_points.max(16);
    let bucket_size = n.div_ceil(cap);
    let mut plot = Vec::with_capacity(n.div_ceil(bucket_size));

    for chunk in samples.points.chunks(bucket_size) {
        let frame_start = chunk.first().unwrap().0;
        let frame_end = chunk.last().unwrap().0;
        let ts = fps.filter(|&f| f > 0.0).map(|f| round2(frame_start as f64 / f));
        let len = chunk.len() as f64;
        let avg_i32 = |f: fn(&(usize, bool, i32, i32, i32, i32, i32, i32, Option<i32>, Option<i32>)) -> i32| {
            (chunk.iter().map(|p| f(p) as f64).sum::<f64>() / len).round() as i32
        };
        let mid_vals: Vec<i32> = chunk.iter().filter_map(|p| p.8).collect();
        let clip_vals: Vec<i32> = chunk.iter().filter_map(|p| p.9).collect();
        plot.push(TrimPlotPoint {
            frame_start,
            frame_end,
            timestamp_sec: ts,
            target_nits,
            lift: avg_i32(|p| p.2),
            gain: avg_i32(|p| p.3),
            gamma: avg_i32(|p| p.4),
            saturation: avg_i32(|p| p.5),
            chroma_weight: avg_i32(|p| p.6),
            ms_weight: avg_i32(|p| p.7),
            mid_contrast: if mid_vals.is_empty() {
                None
            } else {
                Some((mid_vals.iter().map(|&v| v as f64).sum::<f64>() / mid_vals.len() as f64).round() as i32)
            },
            clip_trim: if clip_vals.is_empty() {
                None
            } else {
                Some((clip_vals.iter().map(|&v| v as f64).sum::<f64>() / clip_vals.len() as f64).round() as i32)
            },
        });
    }

    (summary, plot)
}

fn push_l2_sample(map: &mut BTreeMap<u32, TrimSamples>, frame_idx: usize, is_cut: bool, b: &ExtMetadataBlockLevel2) {
    let target_nits = pq_12bit_to_nits(b.target_max_pq).round() as u32;
    let entry = map.entry(target_nits).or_default();
    let lift = b.trim_offset as i32;
    let gain = b.trim_slope as i32;
    let gamma = b.trim_power as i32;
    let sat = b.trim_saturation_gain as i32;
    let chroma = b.trim_chroma_weight as i32;
    let ms = b.ms_weight as i32;
    entry.lift.push(lift);
    entry.gain.push(gain);
    entry.gamma.push(gamma);
    entry.saturation.push(sat);
    entry.chroma_weight.push(chroma);
    entry.ms_weight.push(ms);
    entry.points.push((frame_idx, is_cut, lift, gain, gamma, sat, chroma, ms, None, None));
}

fn push_l8_sample(map: &mut BTreeMap<u32, TrimSamples>, frame_idx: usize, is_cut: bool, b: &ExtMetadataBlockLevel8) {
    let target_nits = u32::from(b.trim_target_nits());
    let entry = map.entry(target_nits).or_default();
    let lift = b.trim_offset as i32;
    let gain = b.trim_slope as i32;
    let gamma = b.trim_power as i32;
    let sat = b.trim_saturation_gain as i32;
    let chroma = b.trim_chroma_weight as i32;
    let ms = b.ms_weight as i32;
    let mid = b.target_mid_contrast as i32;
    let clip = b.clip_trim as i32;
    entry.lift.push(lift);
    entry.gain.push(gain);
    entry.gamma.push(gamma);
    entry.saturation.push(sat);
    entry.chroma_weight.push(chroma);
    entry.ms_weight.push(ms);
    entry.mid_contrast.push(mid);
    entry.clip_trim.push(clip);
    entry.points.push((frame_idx, is_cut, lift, gain, gamma, sat, chroma, ms, Some(mid), Some(clip)));
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Analyzes a slice of parsed `DoviRpu` frames into full VID-02 diagnostics.
pub fn analyze_rpus(rpus: &[DoviRpu], fps: Option<f64>, max_points: usize) -> DolbyVisionRpuStats {
    let total_frames = rpus.len();
    let cap = max_points.max(16);

    let first = rpus.first();
    let profile = first.map(|r| r.dovi_profile);
    let el_type = first.and_then(|r| r.el_type.as_ref()).map(|e| format!("{e:?}"));
    let sub_profile = match (profile, el_type.as_deref()) {
        (Some(7), Some(el)) => Some(format!("7.6 {el}")),
        (Some(8), _) => Some("8.1".into()),
        (Some(5), _) => Some("5".into()),
        (Some(p), _) => Some(p.to_string()),
        _ => None,
    };

    let bl_bit_depth = first.map(|r| (r.header.bl_bit_depth_minus8 + 8) as u8).unwrap_or(10);
    let el_bit_depth = first.map(|r| (r.header.el_bit_depth_minus8 + 8) as u8);
    let vdr_bit_depth = first.map(|r| (r.header.vdr_bit_depth_minus8 + 8) as u8).unwrap_or(12);

    let mut has_cmv40 = false;
    let mut source_min_pq = 0u16;
    let mut source_max_pq = 0u16;
    let mut scene_cut_frames = Vec::new();
    let mut has_non_identity_mapping = false;
    let mut has_mmr_chroma = false;
    let mut has_active_nlq = false;

    let mut l1_raw: Vec<(usize, u16, u16, u16, bool)> = Vec::with_capacity(total_frames);
    let mut l2_map: BTreeMap<u32, TrimSamples> = BTreeMap::new();
    let mut l8_map: BTreeMap<u32, TrimSamples> = BTreeMap::new();
    let mut l5_counts: HashMap<(u16, u16, u16, u16), usize> = HashMap::new();
    let mut l6_counts: HashMap<(u16, u16, u16, u16), usize> = HashMap::new();
    let mut l9_set: BTreeSet<String> = BTreeSet::new();
    let mut l11_set: BTreeSet<String> = BTreeSet::new();

    for (idx, rpu) in rpus.iter().enumerate() {
        let (ni, mmr, nlq) = mapping_flags(rpu.rpu_data_mapping.as_ref(), &rpu.header);
        has_non_identity_mapping |= ni;
        has_mmr_chroma |= mmr;
        has_active_nlq |= nlq;

        if let Some(dm) = &rpu.vdr_dm_data {
            if idx == 0 {
                source_min_pq = dm.source_min_pq;
                source_max_pq = dm.source_max_pq;
            }
            let is_cut = dm.scene_refresh_flag == 1;
            if is_cut {
                scene_cut_frames.push(idx);
            }
            if dm.cmv40_metadata.is_some() {
                has_cmv40 = true;
            }
            if let Some(cm29) = &dm.cmv29_metadata {
                for block in dm_blocks(cm29) {
                    match block {
                        ExtMetadataBlock::Level1(l1) => {
                            l1_raw.push((idx, l1.min_pq, l1.max_pq, l1.avg_pq, is_cut));
                        }
                        ExtMetadataBlock::Level2(l2) => {
                            push_l2_sample(&mut l2_map, idx, is_cut, l2);
                        }
                        ExtMetadataBlock::Level5(l5) => {
                            let key = (
                                l5.active_area_left_offset,
                                l5.active_area_right_offset,
                                l5.active_area_top_offset,
                                l5.active_area_bottom_offset,
                            );
                            *l5_counts.entry(key).or_insert(0) += 1;
                        }
                        ExtMetadataBlock::Level6(l6) => {
                            let key = (
                                l6.max_display_mastering_luminance,
                                l6.min_display_mastering_luminance,
                                l6.max_content_light_level,
                                l6.max_frame_average_light_level,
                            );
                            *l6_counts.entry(key).or_insert(0) += 1;
                        }
                        _ => {}
                    }
                }
            }
            if let Some(cm40) = &dm.cmv40_metadata {
                for block in dm_blocks(cm40) {
                    match block {
                        ExtMetadataBlock::Level8(l8) => {
                            push_l8_sample(&mut l8_map, idx, is_cut, l8);
                        }
                        ExtMetadataBlock::Level9(l9) => {
                            l9_set.insert(format_l9_primary(l9.source_primary_index));
                        }
                        ExtMetadataBlock::Level11(l11) => {
                            l11_set.insert(format!("content_type={}", l11.content_type));
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let scene_count = scene_cut_frames.len().max(usize::from(total_frames > 0));

    // L1 summary + peak-preserving downsampled plot
    let (l1_summary, l1_plot, l1_max_range, l1_avg_range, l1_min_range, l1_max_std_dev, unique_max, unique_avg) =
        if !l1_raw.is_empty() {
            let mut min_pqs: Vec<u16> = Vec::with_capacity(l1_raw.len());
            let mut max_pqs: Vec<u16> = Vec::with_capacity(l1_raw.len());
            let mut avg_pqs: Vec<u16> = Vec::with_capacity(l1_raw.len());
            let mut max_nits_vec: Vec<f64> = Vec::with_capacity(l1_raw.len());
            let mut avg_nits_vec: Vec<f64> = Vec::with_capacity(l1_raw.len());
            let mut min_nits_vec: Vec<f64> = Vec::with_capacity(l1_raw.len());
            let mut uniq_max: BTreeSet<u16> = BTreeSet::new();
            let mut uniq_avg: BTreeSet<u16> = BTreeSet::new();

            for &(_, min_pq, max_pq, avg_pq, _) in &l1_raw {
                min_pqs.push(min_pq);
                max_pqs.push(max_pq);
                avg_pqs.push(avg_pq);
                uniq_max.insert(max_pq);
                uniq_avg.insert(avg_pq);
                min_nits_vec.push(pq_12bit_to_nits(min_pq));
                max_nits_vec.push(pq_12bit_to_nits(max_pq));
                avg_nits_vec.push(pq_12bit_to_nits(avg_pq));
            }

            let min_pq_g = *min_pqs.iter().min().unwrap();
            let max_pq_g = *max_pqs.iter().max().unwrap();
            let avg_pq_g = (avg_pqs.iter().map(|&v| v as u64).sum::<u64>() / avg_pqs.len() as u64) as u16;

            let min_n_min = min_nits_vec.iter().copied().fold(f64::INFINITY, f64::min);
            let min_n_max = min_nits_vec.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let max_n_min = max_nits_vec.iter().copied().fold(f64::INFINITY, f64::min);
            let max_n_max = max_nits_vec.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let avg_n_min = avg_nits_vec.iter().copied().fold(f64::INFINITY, f64::min);
            let avg_n_max = avg_nits_vec.iter().copied().fold(f64::NEG_INFINITY, f64::max);

            let max_n_mean = max_nits_vec.iter().sum::<f64>() / max_nits_vec.len() as f64;
            let avg_n_mean = avg_nits_vec.iter().sum::<f64>() / avg_nits_vec.len() as f64;
            let variance = max_nits_vec
                .iter()
                .map(|&x| (x - max_n_mean).powi(2))
                .sum::<f64>()
                / max_nits_vec.len() as f64;
            let std_dev = variance.sqrt();

            max_nits_vec.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            avg_nits_vec.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

            let summary = L1SummaryStats {
                min_pq: min_pq_g,
                max_pq: max_pq_g,
                avg_pq: avg_pq_g,
                min_nits: round2(min_n_min),
                max_nits: round2(max_n_max),
                avg_nits: round2(avg_n_mean),
                peak_99_nits: round2(percentile_sorted(&max_nits_vec, 0.99)),
                peak_999_nits: round2(percentile_sorted(&max_nits_vec, 0.999)),
                median_avg_nits: round2(percentile_sorted(&avg_nits_vec, 0.50)),
            };

            let bucket_size = l1_raw.len().div_ceil(cap);
            let mut plot = Vec::with_capacity(l1_raw.len().div_ceil(bucket_size));
            for chunk in l1_raw.chunks(bucket_size) {
                let frame_start = chunk.first().unwrap().0;
                let frame_end = chunk.last().unwrap().0;
                let b_min_pq = chunk.iter().map(|c| c.1).min().unwrap();
                let b_max_pq = chunk.iter().map(|c| c.2).max().unwrap();
                let b_avg_pq = (chunk.iter().map(|c| c.3 as u64).sum::<u64>() / chunk.len() as u64) as u16;
                let b_cut = chunk.iter().any(|c| c.4);
                plot.push(L1PlotPoint {
                    frame_start,
                    frame_end,
                    timestamp_sec: fps.filter(|&f| f > 0.0).map(|f| round2(frame_start as f64 / f)),
                    min_pq: b_min_pq,
                    max_pq: b_max_pq,
                    avg_pq: b_avg_pq,
                    min_nits: round2(pq_12bit_to_nits(b_min_pq)),
                    max_nits: round2(pq_12bit_to_nits(b_max_pq)),
                    avg_nits: round2(pq_12bit_to_nits(b_avg_pq)),
                    is_scene_cut: b_cut,
                });
            }

            (
                Some(summary),
                plot,
                round2((max_n_max - max_n_min).max(0.0)),
                round2((avg_n_max - avg_n_min).max(0.0)),
                round2((min_n_max - min_n_min).max(0.0)),
                round2(std_dev),
                uniq_max.len(),
                uniq_avg.len(),
            )
        } else {
            (None, Vec::new(), 0.0, 0.0, 0.0, 0.0, 0, 0)
        };

    // L2 & L8 trims
    let mut l2_targets_nits = Vec::new();
    let mut l2_summaries = Vec::new();
    let mut l2_plot = Vec::new();
    for (target, samples) in &l2_map {
        l2_targets_nits.push(*target);
        let (sum, pts) = downsample_trims(*target, samples, fps, cap);
        l2_summaries.push(sum);
        l2_plot.extend(pts);
    }

    let mut l8_targets_nits = Vec::new();
    let mut l8_summaries = Vec::new();
    let mut l8_plot = Vec::new();
    for (target, samples) in &l8_map {
        l8_targets_nits.push(*target);
        let (sum, pts) = downsample_trims(*target, samples, fps, cap);
        l8_summaries.push(sum);
        l8_plot.extend(pts);
    }

    // L5 summary
    let has_variable_crops = l5_counts.len() > 1;
    let l5_summary = l5_counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|((left, right, top, bottom), frame_count)| L5ActiveAreaSummary {
            left,
            right,
            top,
            bottom,
            frame_count,
            has_variable_crops,
        });

    // L6 entries
    let mut l6_entries: Vec<L6StaticMetadataEntry> = l6_counts
        .into_iter()
        .map(|((max_dml, min_dml, max_cll, max_fall), frame_count)| L6StaticMetadataEntry {
            max_display_mastering_luminance: max_dml,
            min_display_mastering_luminance: min_dml,
            max_content_light_level: max_cll,
            max_frame_average_light_level: max_fall,
            frame_count,
        })
        .collect();
    l6_entries.sort_by(|a, b| b.frame_count.cmp(&a.frame_count));

    // Fake / static Dolby Vision detection
    let has_l2_trims = !l2_targets_nits.is_empty();
    let has_l8_trims = !l8_targets_nits.is_empty();
    let mut reasons = Vec::new();

    let verdict = if total_frames == 0 || l1_summary.is_none() {
        reasons.push("No Level 1 dynamic luminance blocks were found in the RPU.".into());
        FakeDvVerdict::Unknown
    } else if unique_max <= 1 && unique_avg <= 1 && l1_max_range < 1.0 && l1_avg_range < 1.0 {
        reasons.push(
            "Level 1 min/max/avg luminance values are completely constant across all frames."
                .into(),
        );
        if !has_l2_trims && !has_l8_trims {
            reasons.push("No Level 2 or Level 8 creative trims are present.".into());
        }
        FakeDvVerdict::EmptyOrConstantL1
    } else if unique_max <= 2
        && unique_avg <= 3
        && l1_max_range < 15.0
        && l1_avg_range < 5.0
        && !has_l2_trims
        && !has_l8_trims
    {
        reasons.push(format!(
            "Very low L1 variance (max range {l1_max_range:.1} nits, avg range {l1_avg_range:.1} nits, {unique_max} unique max values) and no L2/L8 trims."
        ));
        FakeDvVerdict::LikelyStaticOrFake
    } else if scene_count <= 2 && total_frames >= 240 && l1_max_std_dev < 5.0 {
        reasons.push(format!(
            "Only {scene_count} scene(s) detected across {total_frames} frames with low L1 standard deviation ({l1_max_std_dev:.2} nits)."
        ));
        FakeDvVerdict::LikelyStaticOrFake
    } else {
        reasons.push(format!(
            "Dynamic L1 luminance spans {l1_max_range:.1} nits peak range ({unique_max} unique max values, {scene_count} scenes)."
        ));
        if has_l2_trims {
            reasons.push(format!(
                "Contains CMv2.9 Level 2 creative trims for {} target display(s).",
                l2_targets_nits.len()
            ));
        }
        if has_l8_trims {
            reasons.push(format!(
                "Contains CMv4.0 Level 8 creative trims for {} target display(s).",
                l8_targets_nits.len()
            ));
        }
        if has_non_identity_mapping {
            reasons.push("Contains non-identity reshaping curves in rpu_data_mapping.".into());
        }
        FakeDvVerdict::GenuineDynamic
    };

    let cm_version = if has_cmv40 {
        if has_l2_trims {
            "CMv4.0 (with CMv2.9 fallback)".into()
        } else {
            "CMv4.0".into()
        }
    } else {
        "CMv2.9".into()
    };

    let fake_dv = FakeDvAssessment {
        verdict,
        scene_count,
        total_frames,
        l1_max_range_nits: l1_max_range,
        l1_avg_range_nits: l1_avg_range,
        l1_min_range_nits: l1_min_range,
        l1_max_std_dev_nits: l1_max_std_dev,
        unique_l1_max_values: unique_max,
        unique_l1_avg_values: unique_avg,
        has_cmv40,
        has_l2_trims,
        has_l8_trims,
        has_mapping_curves: has_non_identity_mapping,
        reasons,
    };

    DolbyVisionRpuStats {
        profile,
        sub_profile,
        el_type,
        cm_version,
        bl_bit_depth,
        el_bit_depth,
        vdr_bit_depth,
        total_frames,
        scene_count,
        scene_cut_frames,
        source_min_pq,
        source_max_pq,
        source_min_nits: round2(pq_12bit_to_nits(source_min_pq)),
        source_max_nits: round2(pq_12bit_to_nits(source_max_pq)),
        has_non_identity_mapping,
        has_mmr_chroma,
        has_active_nlq,
        l1_summary,
        l1_plot,
        l2_targets_nits,
        l2_summaries,
        l2_plot,
        l8_targets_nits,
        l8_summaries,
        l8_plot,
        l5_summary,
        l6_entries,
        l9_primaries: l9_set.into_iter().collect(),
        l11_content_types: l11_set.into_iter().collect(),
        fake_dv,
    }
}

#[derive(Debug, Deserialize)]
struct Hdr10PlusJsonDoc {
    #[serde(rename = "SceneInfo", default)]
    scene_info: Vec<Hdr10PlusScene>,
}

#[derive(Debug, Deserialize)]
struct Hdr10PlusScene {
    #[serde(rename = "SceneId")]
    scene_id: Option<u64>,
    #[serde(rename = "LuminanceParameters")]
    luminance: Option<Hdr10PlusLuminance>,
}

#[derive(Debug, Deserialize)]
struct Hdr10PlusLuminance {
    #[serde(rename = "AverageRGB")]
    average_rgb: Option<f64>,
    #[serde(rename = "MaxScl", default)]
    max_scl: Vec<f64>,
    #[serde(rename = "DistributionMaxRGB", default)]
    distribution_max_rgb: Vec<Hdr10PlusDistEntry>,
}

#[derive(Debug, Deserialize)]
struct Hdr10PlusDistEntry {
    #[serde(rename = "Percentage")]
    percentage: Option<u32>,
    #[serde(rename = "Percentile")]
    percentile: Option<f64>,
}

/// Parses an HDR10+ JSON metadata file (as exported by `hdr10plus_tool extract`).
pub fn analyze_hdr10plus_json(
    json_text: &str,
    fps: Option<f64>,
    max_points: usize,
) -> Result<Hdr10PlusStats, HdrAnalysisError> {
    let doc: Hdr10PlusJsonDoc = serde_json::from_str(json_text)?;
    let total_frames = doc.scene_info.len();
    if total_frames == 0 {
        return Ok(Hdr10PlusStats {
            total_frames: 0,
            scene_count: 0,
            max_scl_peak_nits: 0.0,
            avg_nits: 0.0,
            max_scl_range_nits: 0.0,
            is_likely_static: true,
            plot: Vec::new(),
        });
    }

    let mut raw: Vec<(usize, f64, f64, Option<f64>, bool)> = Vec::with_capacity(total_frames);
    let mut prev_scene_id: Option<u64> = None;
    let mut scene_count = 0usize;
    let mut max_scl_min = f64::INFINITY;
    let mut max_scl_max = f64::NEG_INFINITY;
    let mut avg_sum = 0.0f64;

    for (idx, scene) in doc.scene_info.iter().enumerate() {
        let is_cut = match (prev_scene_id, scene.scene_id) {
            (None, Some(_)) => true,
            (Some(p), Some(c)) => p != c,
            _ => idx == 0,
        };
        if is_cut {
            scene_count += 1;
        }
        prev_scene_id = scene.scene_id;

        // HDR10+ JSON values are in 0.1 cd/m^2 units (100000 == 10000 nits)
        let (max_scl_nits, avg_nits, dist_99) = if let Some(lum) = &scene.luminance {
            let max_raw = lum
                .max_scl
                .iter()
                .copied()
                .fold(0.0f64, f64::max);
            let max_n = max_raw / 10.0;
            let avg_n = lum.average_rgb.unwrap_or(0.0) / 10.0;
            let d99 = lum
                .distribution_max_rgb
                .iter()
                .find(|d| d.percentage == Some(99))
                .and_then(|d| d.percentile)
                .map(|v| round2(v / 10.0));
            (max_n, avg_n, d99)
        } else {
            (0.0, 0.0, None)
        };

        max_scl_min = max_scl_min.min(max_scl_nits);
        max_scl_max = max_scl_max.max(max_scl_nits);
        avg_sum += avg_nits;
        raw.push((idx, max_scl_nits, avg_nits, dist_99, is_cut));
    }

    let cap = max_points.max(16);
    let bucket_size = raw.len().div_ceil(cap);
    let mut plot = Vec::with_capacity(raw.len().div_ceil(bucket_size));

    for chunk in raw.chunks(bucket_size) {
        let frame_start = chunk.first().unwrap().0;
        let frame_end = chunk.last().unwrap().0;
        let max_scl = chunk.iter().map(|c| c.1).fold(0.0f64, f64::max);
        let avg = chunk.iter().map(|c| c.2).sum::<f64>() / chunk.len() as f64;
        let d99_vals: Vec<f64> = chunk.iter().filter_map(|c| c.3).collect();
        let d99 = if d99_vals.is_empty() {
            None
        } else {
            Some(round2(d99_vals.iter().copied().fold(0.0f64, f64::max)))
        };
        let is_cut = chunk.iter().any(|c| c.4);
        plot.push(Hdr10PlusPlotPoint {
            frame_start,
            frame_end,
            timestamp_sec: fps.filter(|&f| f > 0.0).map(|f| round2(frame_start as f64 / f)),
            max_scl_nits: round2(max_scl),
            avg_nits: round2(avg),
            distribution_99_nits: d99,
            is_scene_cut: is_cut,
        });
    }

    let range = (max_scl_max - max_scl_min).max(0.0);
    Ok(Hdr10PlusStats {
        total_frames,
        scene_count: scene_count.max(1),
        max_scl_peak_nits: round2(max_scl_max.max(0.0)),
        avg_nits: round2(avg_sum / total_frames as f64),
        max_scl_range_nits: round2(range),
        is_likely_static: range < 10.0,
        plot,
    })
}

fn parse_declared_peak_nits(max_cll: Option<u32>, mastering_display: Option<&str>) -> Option<f64> {
    if let Some(v) = max_cll.map(|x| x as f64) {
        if v > 100.0 && v <= 10_000.0 {
            return Some(v);
        }
    }
    if let Some(md) = mastering_display {
        // Common format: "...L(10000000,1)" or "L(40000000,50)" or "max 1000 nits"
        if let Some(idx) = md.find("L(") {
            let after = &md[idx + 2..];
            if let Some(num) = after.split(',').next() {
                if let Ok(raw) = num.trim().parse::<f64>() {
                    let nits = if raw > 20_000.0 { raw / 10_000.0 } else { raw };
                    if nits > 100.0 && nits <= 10_000.0 {
                        return Some(nits);
                    }
                }
            }
        }
        let lower = md.to_ascii_lowercase();
        if let Some(idx) = lower.find("max") {
            let tokens = lower[idx + 3..].split_whitespace();
            for t in tokens {
                let clean = t.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
                if let Ok(v) = clean.parse::<f64>() {
                    if v > 100.0 && v <= 10_000.0 {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

fn summarize_rpu_chunk(
    rpus: &[DoviRpu],
    timestamp_sec: Option<f64>,
    bl_peak_threshold_nits: f64,
) -> FelSamplePoint {
    let mut l1_min = f64::INFINITY;
    let mut l1_max = 0.0f64;
    let mut l1_avg_sum = 0.0f64;
    let mut l1_avg_cnt = 0usize;
    let mut has_ni = false;
    let mut has_mmr = false;
    let mut has_nlq = false;

    for rpu in rpus {
        let (ni, mmr, nlq) = mapping_flags(rpu.rpu_data_mapping.as_ref(), &rpu.header);
        has_ni |= ni;
        has_mmr |= mmr;
        has_nlq |= nlq;

        if let Some(dm) = &rpu.vdr_dm_data {
            if let Some(cm29) = &dm.cmv29_metadata {
                for block in dm_blocks(cm29) {
                    if let ExtMetadataBlock::Level1(l1) = block {
                        l1_min = l1_min.min(pq_12bit_to_nits(l1.min_pq));
                        l1_max = l1_max.max(pq_12bit_to_nits(l1.max_pq));
                        l1_avg_sum += pq_12bit_to_nits(l1.avg_pq);
                        l1_avg_cnt += 1;
                    }
                }
            }
        }
    }

    if !l1_min.is_finite() {
        l1_min = 0.0;
    }
    let l1_avg = if l1_avg_cnt > 0 {
        l1_avg_sum / l1_avg_cnt as f64
    } else {
        0.0
    };
    let is_complex = l1_max > bl_peak_threshold_nits || has_ni || has_mmr || has_active_nlq_meaningful(has_nlq, l1_max, bl_peak_threshold_nits);

    FelSamplePoint {
        timestamp_sec: timestamp_sec.map(round2),
        frame_count: rpus.len(),
        l1_min_nits: round2(l1_min),
        l1_max_nits: round2(l1_max),
        l1_avg_nits: round2(l1_avg),
        has_non_identity_mapping: has_ni,
        has_mmr_chroma: has_mmr,
        has_active_nlq: has_nlq,
        pixel_delta_max: None,
        pixel_delta_avg: None,
        is_complex,
    }
}

fn has_active_nlq_meaningful(has_nlq: bool, l1_max: f64, threshold: f64) -> bool {
    has_nlq && l1_max >= threshold * 0.9
}

async fn run_pixel_verify(
    input_path: &Path,
    sample_ts: f64,
    tools: &HashMap<ToolKind, PathBuf>,
    work_dir: &Path,
) -> Result<(f64, f64), HdrAnalysisError> {
    let vspipe = tools
        .get(&ToolKind::VsPipe)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::VsPipe))?;
    let felbaker = tools
        .get(&ToolKind::FelBaker)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::FelBaker))?;
    let ffms2 = tools
        .get(&ToolKind::Ffms2)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::Ffms2))?;
    let dovi = tools
        .get(&ToolKind::DoviTool)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::DoviTool))?;
    let ffmpeg = tools
        .get(&ToolKind::Ffmpeg)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::Ffmpeg))?;

    // Python embeddable lives at tools/vs/python.exe relative to tools/vs/Lib/site-packages/vapoursynth/vspipe.exe
    let vs_root = vspipe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .ok_or_else(|| HdrAnalysisError::UnsupportedInput("Cannot locate VapourSynth root directory".into()))?;
    let python_exe = vs_root.join("python.exe");
    if !python_exe.is_file() {
        return Err(HdrAnalysisError::UnsupportedInput(format!(
            "Embedded Python not found at {}",
            python_exe.display()
        )));
    }

    let clip_hevc = work_dir.join("pv_clip.hevc");
    let bl_hevc = work_dir.join("pv_BL.hevc");
    let el_hevc = work_dir.join("pv_EL.hevc");

    let ff_args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-ss".to_string(),
        format!("{sample_ts:.3}"),
        "-i".to_string(),
        input_path.to_string_lossy().to_string(),
        "-t".to_string(),
        "1.0".to_string(),
        "-map".to_string(),
        "0:v:0".to_string(),
        "-c:v".to_string(),
        "copy".to_string(),
        "-bsf:v".to_string(),
        "hevc_mp4toannexb".to_string(),
        "-f".to_string(),
        "hevc".to_string(),
        "-y".to_string(),
        clip_hevc.to_string_lossy().to_string(),
    ];
    run_tool_capture(ffmpeg, ToolKind::Ffmpeg, &ff_args, None).await?;

    let demux_args = vec![
        "demux".to_string(),
        clip_hevc.to_string_lossy().to_string(),
        "--bl-out".to_string(),
        bl_hevc.to_string_lossy().to_string(),
        "--el-out".to_string(),
        el_hevc.to_string_lossy().to_string(),
    ];
    run_tool_capture(dovi, ToolKind::DoviTool, &demux_args, Some(work_dir)).await?;

    let ffms2_lit = serde_json::to_string(&ffms2.to_string_lossy().to_string())?;
    let fel_lit = serde_json::to_string(&felbaker.to_string_lossy().to_string())?;
    let bl_lit = serde_json::to_string(&bl_hevc.to_string_lossy().to_string())?;
    let el_lit = serde_json::to_string(&el_hevc.to_string_lossy().to_string())?;

    let script_path = work_dir.join("pv_check.py");
    let script = format!(
        r#"import json, vapoursynth as vs
core = vs.core
core.std.LoadPlugin({ffms2_lit})
core.std.LoadPlugin({fel_lit})
bl = core.ffms2.Source({bl_lit})
el = core.ffms2.Source({el_lit})
baked = core.fel.Bake(bl, el, no_resample=0)
baked10 = core.resize.Bilinear(
    baked,
    format=vs.YUV420P10,
    matrix_in_s="rgb",
    transfer_in_s="st2084",
    primaries_in_s="2020",
    range_in_s="full",
    matrix_s="2020ncl",
    transfer_s="st2084",
    primaries_s="2020",
    range_s="limited",
)
diff = core.std.PlaneStats(bl, baked10, plane=0)
n = min(diff.num_frames, 8)
vals = []
for i in range(n):
    f = diff.get_frame(i)
    vals.append(float(f.props.get("PlaneStatsDiff", 0.0)))
max_d = max(vals) if vals else 0.0
avg_d = (sum(vals) / len(vals)) if vals else 0.0
print(json.dumps({{"max": max_d, "avg": avg_d}}))
"#
    );
    std::fs::write(&script_path, script)?;

    let mut cmd = build_hidden_command(&python_exe, ToolKind::VsPipe);
    // Ensure PATH includes both VS root (python312.dll) and vspipe dir
    let mut paths = vec![vs_root.to_path_buf()];
    if let Some(vp) = vspipe.parent() {
        paths.push(vp.to_path_buf());
    }
    if let Some(existing) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&existing) {
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
    cmd.env("PYTHONNOUSERSITE", "1")
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONHOME")
        .arg(&script_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let job = Win32JobObject::new().ok();
    let child = cmd.spawn()?;
    attach_analysis_child_controls(child.id(), job.as_ref());
    let output = child.wait_with_output().await?;
    drop(job);
    if !output.status.success() {
        return Err(HdrAnalysisError::ToolFailed {
            tool: ToolKind::VsPipe,
            code: output.status.code(),
            detail: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    let out_str = String::from_utf8_lossy(&output.stdout);
    let last_line = out_str.lines().rev().find(|l| l.trim().starts_with('{')).unwrap_or("{}");
    let val: Value = serde_json::from_str(last_line)?;
    let max_d = val.get("max").and_then(Value::as_f64).unwrap_or(0.0);
    let avg_d = val.get("avg").and_then(Value::as_f64).unwrap_or(0.0);
    Ok((round2(max_d * 100.0) / 100.0, round2(avg_d * 100.0) / 100.0))
}

/// Inspects a Dolby Vision Profile 7 stream for complex FEL data that would be clipped by simple MEL conversion (VID-01).
pub async fn inspect_dv_fel(
    path: &Path,
    deep_scan: bool,
    pixel_verify: bool,
    toolchain: &ToolchainManager,
) -> Result<DvFelAnalysis, HdrAnalysisError> {
    inspect_dv_fel_with_progress(path, deep_scan, pixel_verify, toolchain, None).await
}

/// Same as [`inspect_dv_fel`] with an optional live progress callback.
pub async fn inspect_dv_fel_with_progress(
    path: &Path,
    deep_scan: bool,
    pixel_verify: bool,
    toolchain: &ToolchainManager,
    progress: Option<HdrProgressCallback>,
) -> Result<DvFelAnalysis, HdrAnalysisError> {
    inspect_dv_fel_with_progress_cached(path, deep_scan, pixel_verify, toolchain, None, progress)
        .await
}

/// Same as [`inspect_dv_fel_with_progress`] while reusing a shared `MediaGraphCache` when available.
pub async fn inspect_dv_fel_with_progress_cached(
    path: &Path,
    deep_scan: bool,
    pixel_verify: bool,
    toolchain: &ToolchainManager,
    graph_cache: Option<&MediaGraphCache>,
    progress: Option<HdrProgressCallback>,
) -> Result<DvFelAnalysis, HdrAnalysisError> {
    if !path.is_file() {
        return Err(HdrAnalysisError::InputNotFound(path.to_path_buf()));
    }

    let tools = toolchain.resolve_paths();
    let mut warnings = Vec::new();
    let mut bl_declared_peak_nits: Option<f64> = None;
    let mut duration_sec: Option<f64> = None;
    let mut source_profile: Option<u8> = None;
    let mut el_type: Option<String> = None;

    if !is_rpu_bin_file(path) && !is_raw_hevc_file(path) {
        emit_progress(
            progress.as_ref(),
            "probing",
            "Inspecting container metadata...",
            None,
            None,
            None,
        );
        match inspect_container_metadata(path, &tools, graph_cache).await {
            Ok(graph) => {
                duration_sec = graph.duration_ms.map(|ms| ms as f64 / 1000.0);
                if let Some(video) = graph.tracks.iter().find(|t| t.kind == TrackKind::Video) {
                    if let TrackDetails::Video(v) = &video.details {
                        if let Some(dv) = &v.hdr.dolby_vision {
                            source_profile = match dv.profile {
                                nexusmuxer_protocol::DolbyVisionProfile::Profile4 => Some(4),
                                nexusmuxer_protocol::DolbyVisionProfile::Profile5 => Some(5),
                                nexusmuxer_protocol::DolbyVisionProfile::Profile7 => Some(7),
                                nexusmuxer_protocol::DolbyVisionProfile::Profile8_1
                                | nexusmuxer_protocol::DolbyVisionProfile::Profile8_2
                                | nexusmuxer_protocol::DolbyVisionProfile::Profile8_4 => Some(8),
                                nexusmuxer_protocol::DolbyVisionProfile::Other(0) => None,
                                nexusmuxer_protocol::DolbyVisionProfile::Other(p) => Some(p),
                            };
                            el_type = dv.enhancement_layer.map(|el| match el {
                                EnhancementLayerType::Mel => "MEL".to_string(),
                                EnhancementLayerType::Fel => "FEL".to_string(),
                                EnhancementLayerType::Unknown => "Unknown".to_string(),
                            });
                        }
                        bl_declared_peak_nits =
                            parse_declared_peak_nits(v.hdr.max_cll, v.hdr.mastering_display.as_deref());
                    }
                }
            }
            Err(e) => {
                warnings.push(format!("Container probe failed ({e}); continuing with direct RPU extraction."));
            }
        }
    }

    let peak_base = bl_declared_peak_nits.unwrap_or(FEL_DEFAULT_BL_PEAK_NITS);
    let threshold_nits = peak_base + FEL_PEAK_EXCESS_THRESHOLD_NITS;
    let work_dir = TempWorkDir::new("nexmux_fel")?;

    let use_full_scan = deep_scan
        || is_rpu_bin_file(path)
        || is_raw_hevc_file(path)
        || duration_sec.is_none_or(|d| d < 30.0);

    let mut samples = Vec::new();
    let mut total_frames_sampled = 0usize;

    if use_full_scan {
        let rpu_path =
            get_or_extract_rpu_cached(path, &tools, duration_sec, progress.as_ref(), None).await?;

        emit_progress(
            progress.as_ref(),
            "parsing_rpu",
            "Parsing extracted RPU frames...",
            None,
            None,
            None,
        );
        let rpus = tokio::task::spawn_blocking(move || parse_rpu_file(&rpu_path))
            .await
            .map_err(|e| HdrAnalysisError::RpuParseFailed(e.to_string()))?
            .map_err(|e| HdrAnalysisError::RpuParseFailed(e.to_string()))?;

        if let Some(first) = rpus.first() {
            if source_profile.is_none() {
                source_profile = Some(first.dovi_profile);
            }
            if el_type.is_none() {
                el_type = first.el_type.as_ref().map(|e| format!("{e:?}"));
            }
        }

        total_frames_sampled = rpus.len();
        if !rpus.is_empty() {
            let chunk_size = rpus.len().div_ceil(QUICK_SCAN_SAMPLE_COUNT);
            for (ci, chunk) in rpus.chunks(chunk_size).enumerate() {
                let ts = duration_sec.map(|d| d * ((ci as f64 + 0.5) / QUICK_SCAN_SAMPLE_COUNT as f64));
                samples.push(summarize_rpu_chunk(chunk, ts, threshold_nits));
            }
        }
    } else {
        let dur = duration_sec.unwrap_or(60.0);
        let sem = Arc::new(Semaphore::new(QUICK_SCAN_CONCURRENCY));
        let completed = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::with_capacity(QUICK_SCAN_SAMPLE_COUNT);

        emit_progress(
            progress.as_ref(),
            "sampling",
            format!("Sampling 0/{QUICK_SCAN_SAMPLE_COUNT} windows..."),
            Some(0.0),
            None,
            None,
        );

        for i in 0..QUICK_SCAN_SAMPLE_COUNT {
            let pct = 0.05 + (i as f64) * 0.10;
            let ts = (dur * pct).clamp(0.0, (dur - 1.5).max(0.0));
            let sample_rpu = work_dir.path().join(format!("sample_{i:02}.bin"));
            let input_owned = path.to_path_buf();
            let tools_clone = tools.clone();
            let sem_clone = Arc::clone(&sem);
            let done_clone = Arc::clone(&completed);
            let cb_clone = progress.clone();

            tasks.push(tokio::spawn(async move {
                let _permit = sem_clone.acquire_owned().await.ok()?;
                let res = extract_rpu_to_file(
                    &input_owned,
                    &sample_rpu,
                    Some(ts),
                    Some(1.0),
                    &tools_clone,
                    None,
                    None,
                    None,
                )
                .await;
                let parsed = if res.is_ok() {
                    tokio::task::spawn_blocking(move || parse_rpu_file(&sample_rpu))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .filter(|v| !v.is_empty())
                } else {
                    None
                };
                let finished = done_clone.fetch_add(1, AtomicOrdering::Relaxed) + 1;
                emit_progress(
                    cb_clone.as_ref(),
                    "sampling",
                    format!("Sampling {finished}/{QUICK_SCAN_SAMPLE_COUNT} windows..."),
                    Some((finished as f32 / QUICK_SCAN_SAMPLE_COUNT as f32) * 100.0),
                    None,
                    None,
                );
                parsed.map(|rpus| (ts, rpus))
            }));
        }

        for t in tasks {
            if let Ok(Some((ts, rpus))) = t.await {
                if source_profile.is_none() {
                    source_profile = rpus.first().map(|r| r.dovi_profile);
                }
                if el_type.is_none() {
                    el_type = rpus
                        .first()
                        .and_then(|r| r.el_type.as_ref())
                        .map(|e| format!("{e:?}"));
                }
                total_frames_sampled += rpus.len();
                samples.push(summarize_rpu_chunk(&rpus, Some(ts), threshold_nits));
            }
        }
        samples.sort_by(|a, b| {
            a.timestamp_sec
                .unwrap_or(0.0)
                .partial_cmp(&b.timestamp_sec.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }

    let global_l1_max_nits = samples
        .iter()
        .map(|s| s.l1_max_nits)
        .reduce(f64::max)
        .map(round2);
    let peak_excess_nits = global_l1_max_nits.map(|m| round2((m - peak_base).max(0.0)));
    let has_non_identity_mapping = samples.iter().any(|s| s.has_non_identity_mapping);
    let has_mmr_chroma = samples.iter().any(|s| s.has_mmr_chroma);
    let has_active_nlq = samples.iter().any(|s| s.has_active_nlq);

    // Optional VapourSynth pixel verification on the highest-L1 sample (or midpoint)
    let mut pixel_verified = false;
    let mut max_pixel_delta: Option<f64> = None;
    if pixel_verify && !is_rpu_bin_file(path) && source_profile == Some(7) {
        let can_pv = [
            ToolKind::VsPipe,
            ToolKind::FelBaker,
            ToolKind::Ffms2,
            ToolKind::DoviTool,
            ToolKind::Ffmpeg,
        ]
        .iter()
        .all(|t| tools.contains_key(t));

        if can_pv {
            let best_ts = samples
                .iter()
                .max_by(|a, b| {
                    a.l1_max_nits
                        .partial_cmp(&b.l1_max_nits)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .and_then(|s| s.timestamp_sec)
                .or_else(|| duration_sec.map(|d| d * 0.5))
                .unwrap_or(0.0);

            emit_progress(
                progress.as_ref(),
                "pixel_verify",
                format!("Running VapourSynth pixel verification at {best_ts:.1}s..."),
                None,
                None,
                None,
            );
            match run_pixel_verify(path, best_ts, &tools, work_dir.path()).await {
                Ok((max_d, avg_d)) => {
                    pixel_verified = true;
                    max_pixel_delta = Some(max_d);
                    if let Some(s) = samples.iter_mut().max_by(|a, b| {
                        a.l1_max_nits
                            .partial_cmp(&b.l1_max_nits)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    }) {
                        s.pixel_delta_max = Some(max_d);
                        s.pixel_delta_avg = Some(avg_d);
                    }
                }
                Err(e) => {
                    warnings.push(format!("Pixel verification skipped: {e}"));
                }
            }
        } else {
            warnings.push(
                "Pixel verification requested, but VapourSynth / felbaker / ffms2 tools are not all installed."
                    .into(),
            );
        }
    }

    let is_complex = samples.iter().any(|s| s.is_complex)
        || max_pixel_delta.is_some_and(|d| d > 0.015);

    let (classification, recommended_action, summary) = match (source_profile, el_type.as_deref()) {
        (None, _) => (
            FelClassification::Unknown,
            FelRecommendedAction::None,
            "No Dolby Vision Profile 7 RPU metadata detected in this input.".into(),
        ),
        (Some(7), Some("MEL")) => (
            FelClassification::Mel,
            FelRecommendedAction::ConvertDv7To81,
            "Profile 7 MEL (Minimal Enhancement Layer): lossless conversion to Profile 8.1 is safe."
                .into(),
        ),
        (Some(7), _) if is_complex => (
            FelClassification::ComplexFel,
            FelRecommendedAction::BakeDv7FelTo81,
            format!(
                "Complex FEL detected (peak L1 {:.0} nits vs {:.0} nits threshold{}{}{}). Baking to Profile 8.1 is recommended to avoid clipping.",
                global_l1_max_nits.unwrap_or(0.0),
                threshold_nits,
                if has_non_identity_mapping { ", non-identity mapping" } else { "" },
                if has_mmr_chroma { ", MMR chroma" } else { "" },
                if has_active_nlq { ", active NLQ" } else { "" },
            ),
        ),
        (Some(7), _) => (
            FelClassification::SimpleFel,
            FelRecommendedAction::ConvertDv7To81,
            "Simple/benign FEL detected with no excess L1 brightness or complex reshaping curves; lossless conversion to Profile 8.1 is likely safe."
                .into(),
        ),
        (Some(p), _) => (
            FelClassification::NotProfile7,
            FelRecommendedAction::None,
            format!("Stream is Dolby Vision Profile {p} (not Profile 7); no FEL baking needed."),
        ),
    };

    Ok(DvFelAnalysis {
        path: path.to_path_buf(),
        source_profile,
        el_type,
        classification,
        recommended_action,
        deep_scan: use_full_scan,
        pixel_verified,
        total_frames_sampled,
        bl_declared_peak_nits: bl_declared_peak_nits.map(round2),
        global_l1_max_nits,
        peak_excess_nits,
        has_non_identity_mapping,
        has_mmr_chroma,
        has_active_nlq,
        max_pixel_delta,
        samples,
        summary,
        warnings,
    })
}

/// Extracts and analyzes Dolby Vision RPU (L1/L2/L8/L5/L6/L9/L11 + Fake DV check)
/// and/or HDR10+ dynamic metadata for a container, raw HEVC, RPU `.bin`, or HDR10+ `.json` (VID-02).
pub async fn inspect_dynamic_hdr_stats(
    path: &Path,
    max_points: Option<usize>,
    toolchain: &ToolchainManager,
) -> Result<DynamicHdrStats, HdrAnalysisError> {
    inspect_dynamic_hdr_stats_with_progress(path, max_points, toolchain, None).await
}

/// Same as [`inspect_dynamic_hdr_stats`] with an optional live progress callback.
pub async fn inspect_dynamic_hdr_stats_with_progress(
    path: &Path,
    max_points: Option<usize>,
    toolchain: &ToolchainManager,
    progress: Option<HdrProgressCallback>,
) -> Result<DynamicHdrStats, HdrAnalysisError> {
    inspect_dynamic_hdr_stats_with_progress_cached(path, max_points, toolchain, None, progress)
        .await
}

/// Same as [`inspect_dynamic_hdr_stats_with_progress`] while reusing a shared `MediaGraphCache` when available.
pub async fn inspect_dynamic_hdr_stats_with_progress_cached(
    path: &Path,
    max_points: Option<usize>,
    toolchain: &ToolchainManager,
    graph_cache: Option<&MediaGraphCache>,
    progress: Option<HdrProgressCallback>,
) -> Result<DynamicHdrStats, HdrAnalysisError> {
    inspect_dynamic_hdr_stats_with_progress_cached_cancellable(
        path,
        max_points,
        toolchain,
        graph_cache,
        progress,
        None,
    )
    .await
}

/// Same as [`inspect_dynamic_hdr_stats_with_progress_cached`] with an optional cancellation receiver
/// that terminates active child processes via Win32 Job Object and discards partial cache files.
pub async fn inspect_dynamic_hdr_stats_with_progress_cached_cancellable(
    path: &Path,
    max_points: Option<usize>,
    toolchain: &ToolchainManager,
    graph_cache: Option<&MediaGraphCache>,
    progress: Option<HdrProgressCallback>,
    mut cancel: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<DynamicHdrStats, HdrAnalysisError> {
    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }
    if !path.is_file() {
        return Err(HdrAnalysisError::InputNotFound(path.to_path_buf()));
    }

    let cap = max_points.unwrap_or(DEFAULT_MAX_PLOT_POINTS).clamp(32, 2000);
    let tools = toolchain.resolve_paths();
    let mut warnings = Vec::new();
    let mut fps: Option<f64> = None;
    let mut duration_sec: Option<f64> = None;
    let mut dovi_rpu: Option<DolbyVisionRpuStats> = None;
    let mut hdr10_plus: Option<Hdr10PlusStats> = None;

    if is_rpu_bin_file(path) {
        let p = path.to_path_buf();
        let stats = tokio::task::spawn_blocking(move || {
            let rpus = parse_rpu_file(&p).map_err(|e| HdrAnalysisError::RpuParseFailed(e.to_string()))?;
            Ok::<_, HdrAnalysisError>(analyze_rpus(&rpus, None, cap))
        })
        .await
        .map_err(|e| HdrAnalysisError::RpuParseFailed(e.to_string()))??;
        dovi_rpu = Some(stats);
        return Ok(DynamicHdrStats {
            path: path.to_path_buf(),
            fps: None,
            duration_sec: None,
            dovi_rpu,
            hdr10_plus: None,
            warnings,
        });
    }

    if is_hdr10plus_json_file(path) {
        let p = path.to_path_buf();
        let stats = tokio::task::spawn_blocking(move || {
            let text = std::fs::read_to_string(&p)?;
            analyze_hdr10plus_json(&text, None, cap)
        })
        .await
        .map_err(|e| HdrAnalysisError::ProbeFailed(format!("HDR10+ parser task failed: {e}")))??;
        hdr10_plus = Some(stats);
        return Ok(DynamicHdrStats {
            path: path.to_path_buf(),
            fps: None,
            duration_sec: None,
            dovi_rpu: None,
            hdr10_plus,
            warnings,
        });
    }

    let mut try_dv = true;
    let mut try_hdr10p = true;

    if !is_raw_hevc_file(path) {
        emit_progress(
            progress.as_ref(),
            "probing",
            "Inspecting container metadata...",
            None,
            None,
            None,
        );
        let probe_res = tokio::select! {
            r = inspect_container_metadata(path, &tools, graph_cache) => r,
            _ = wait_cancelled(&mut cancel) => return Err(HdrAnalysisError::Cancelled),
        };
        match probe_res {
            Ok(graph) => {
                duration_sec = graph.duration_ms.map(|ms| ms as f64 / 1000.0);
                if let Some(video) = graph.tracks.iter().find(|t| t.kind == TrackKind::Video) {
                    if let TrackDetails::Video(v) = &video.details {
                        fps = v.frame_rate.as_ref().and_then(|r| {
                            if r.den > 0 {
                                Some(r.num as f64 / r.den as f64)
                            } else {
                                None
                            }
                        });
                        try_dv = v.hdr.dolby_vision.is_some();
                        try_hdr10p = v.hdr.has_hdr10_plus;
                    }
                }
            }
            Err(e) => {
                warnings.push(format!("Container probe failed ({e}); attempting direct extraction."));
            }
        }
    }

    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }

    if try_dv && tools.contains_key(&ToolKind::DoviTool) {
        match get_or_extract_rpu_cached(
            path,
            &tools,
            duration_sec,
            progress.as_ref(),
            cancel.clone(),
        )
        .await
        {
            Ok(rpu_path) => {
                if is_cancelled(cancel.as_ref()) {
                    return Err(HdrAnalysisError::Cancelled);
                }
                emit_progress(
                    progress.as_ref(),
                    "parsing_rpu",
                    "Analyzing Dolby Vision RPU statistics...",
                    None,
                    None,
                    None,
                );
                let fps_copy = fps;
                match tokio::task::spawn_blocking(move || {
                    parse_rpu_file(&rpu_path)
                        .map(|rpus| (!rpus.is_empty()).then(|| analyze_rpus(&rpus, fps_copy, cap)))
                        .map_err(|e| e.to_string())
                })
                .await
                {
                    Ok(Ok(Some(stats))) => {
                        dovi_rpu = Some(stats);
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => warnings.push(format!("Failed to parse extracted RPU: {e}")),
                    Err(e) => warnings.push(format!("RPU parser task failed: {e}")),
                }
            }
            Err(HdrAnalysisError::Cancelled) => return Err(HdrAnalysisError::Cancelled),
            Err(e) => warnings.push(format!("Dolby Vision RPU extraction skipped: {e}")),
        }
    }

    if is_cancelled(cancel.as_ref()) {
        return Err(HdrAnalysisError::Cancelled);
    }

    if try_hdr10p && tools.contains_key(&ToolKind::Hdr10PlusTool) {
        match get_or_extract_hdr10plus_cached(
            path,
            &tools,
            duration_sec,
            progress.as_ref(),
            cancel.clone(),
        )
        .await
        {
            Ok(json_path) => {
                if is_cancelled(cancel.as_ref()) {
                    return Err(HdrAnalysisError::Cancelled);
                }
                emit_progress(
                    progress.as_ref(),
                    "parsing_hdr10plus",
                    "Analyzing HDR10+ dynamic metadata...",
                    None,
                    None,
                    None,
                );
                let fps_copy = fps;
                match tokio::task::spawn_blocking(move || {
                    let text = std::fs::read_to_string(&json_path)
                        .map_err(|e| format!("Failed to read extracted HDR10+ JSON: {e}"))?;
                    let stats = analyze_hdr10plus_json(&text, fps_copy, cap)
                        .map_err(|e| format!("Failed to parse HDR10+ JSON: {e}"))?;
                    Ok::<_, String>((stats.total_frames > 0).then_some(stats))
                })
                .await
                {
                    Ok(Ok(Some(stats))) => hdr10_plus = Some(stats),
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => warnings.push(e),
                    Err(e) => warnings.push(format!("HDR10+ parser task failed: {e}")),
                }
            }
            Err(HdrAnalysisError::Cancelled) => return Err(HdrAnalysisError::Cancelled),
            Err(e) => warnings.push(format!("HDR10+ extraction skipped: {e}")),
        }
    }

    if dovi_rpu.is_none() && hdr10_plus.is_none() {
        warnings.push("No Dolby Vision RPU or HDR10+ dynamic metadata found in this file.".into());
    }

    Ok(DynamicHdrStats {
        path: path.to_path_buf(),
        fps: fps.map(round2),
        duration_sec: duration_sec.map(round2),
        dovi_rpu,
        hdr10_plus,
        warnings,
    })
}

/// Applies RPU Metadata Studio edits via `dovi_tool editor` with atomic `.part.bin` commit (VID-02).
pub async fn edit_rpu_metadata(
    spec: &RpuStudioEditSpec,
    toolchain: &ToolchainManager,
) -> Result<RpuEditResult, HdrAnalysisError> {
    edit_rpu_metadata_with_progress(spec, toolchain, None).await
}

/// Same as [`edit_rpu_metadata`] with an optional live progress callback.
pub async fn edit_rpu_metadata_with_progress(
    spec: &RpuStudioEditSpec,
    toolchain: &ToolchainManager,
    progress: Option<HdrProgressCallback>,
) -> Result<RpuEditResult, HdrAnalysisError> {
    edit_rpu_metadata_with_progress_cached(spec, toolchain, None, progress).await
}

/// Same as [`edit_rpu_metadata_with_progress`] while reusing a shared `MediaGraphCache` when available.
pub async fn edit_rpu_metadata_with_progress_cached(
    spec: &RpuStudioEditSpec,
    toolchain: &ToolchainManager,
    graph_cache: Option<&MediaGraphCache>,
    progress: Option<HdrProgressCallback>,
) -> Result<RpuEditResult, HdrAnalysisError> {
    if !spec.input_path.is_file() {
        return Err(HdrAnalysisError::InputNotFound(spec.input_path.clone()));
    }
    let tools = toolchain.resolve_paths();
    let dovi = tools
        .get(&ToolKind::DoviTool)
        .ok_or(HdrAnalysisError::MissingTool(ToolKind::DoviTool))?;

    let work_dir = TempWorkDir::new("nexmux_rpuedit")?;
    let mut warnings = Vec::new();
    let mut changes_applied = Vec::new();

    // Allow editing directly from a container (.mkv/.mp4/.ts) or raw .hevc by extracting (or reusing cached) RPU
    let source_rpu_path = if is_rpu_bin_file(&spec.input_path) {
        spec.input_path.clone()
    } else if let Some(cached) = cached_artifact_if_present(&spec.input_path, "rpu", "bin") {
        emit_progress(
            progress.as_ref(),
            "extracting_rpu",
            "Using cached Dolby Vision RPU...",
            Some(100.0),
            None,
            None,
        );
        cached
    } else {
        let mut dur = None;
        if !is_raw_hevc_file(&spec.input_path) {
            emit_progress(
                progress.as_ref(),
                "probing",
                "Inspecting container metadata...",
                None,
                None,
                None,
            );
            if let Ok(graph) =
                inspect_container_metadata(&spec.input_path, &tools, graph_cache).await
            {
                dur = graph.duration_ms.map(|ms| ms as f64 / 1000.0);
            }
        }
        get_or_extract_rpu_cached(&spec.input_path, &tools, dur, progress.as_ref(), None).await?
    };

    emit_progress(
        progress.as_ref(),
        "parsing_rpu",
        "Reading RPU metadata snapshot...",
        None,
        None,
        None,
    );

    // Parse "before" snapshot
    let in_path = source_rpu_path.clone();
    let before_rpus = tokio::task::spawn_blocking(move || parse_rpu_file(&in_path))
        .await
        .map_err(|e| HdrAnalysisError::RpuParseFailed(e.to_string()))?
        .map_err(|e| HdrAnalysisError::RpuParseFailed(e.to_string()))?;
    let before = summarize_compact(&before_rpus);
    drop(before_rpus);

    // Build exact dovi_tool 2.3.4 editor JSON config (`#[serde(deny_unknown_fields)]`)
    let mut cfg = Map::new();

    if let Some(mode) = spec.mode {
        if !matches!(mode, 0 | 2 | 3) {
            return Err(HdrAnalysisError::InvalidSpec(format!(
                "Unsupported dovi_tool mode {mode}; expected 0, 2, or 3."
            )));
        }
        // Validate conversion mode exists
        let _ = ConversionMode::from(mode);
        cfg.insert("mode".into(), json!(mode));
        changes_applied.push(format!("mode={mode}"));
    }
    if spec.remove_cmv4 {
        cfg.insert("remove_cmv4".into(), json!(true));
        changes_applied.push("remove_cmv4=true".into());
    }
    if spec.remove_mapping {
        cfg.insert("remove_mapping".into(), json!(true));
        changes_applied.push("remove_mapping=true".into());
    }
    if spec.crop_l5 || spec.drop_l5 {
        let mut active = Map::new();
        if spec.crop_l5 {
            active.insert("crop".into(), json!(true));
            changes_applied.push("L5 crop (zero offsets)".into());
        }
        if spec.drop_l5 {
            active.insert("drop_l5".into(), json!(true));
            changes_applied.push("drop_l5=true".into());
        }
        cfg.insert("active_area".into(), Value::Object(active));
    }
    if let Some(l6) = &spec.l6 {
        cfg.insert(
            "level6".into(),
            json!({
                "max_display_mastering_luminance": l6.max_display_mastering_luminance,
                "min_display_mastering_luminance": l6.min_display_mastering_luminance,
                "max_content_light_level": l6.max_content_light_level,
                "max_frame_average_light_level": l6.max_frame_average_light_level,
            }),
        );
        changes_applied.push(format!(
            "L6 updated (DML {}/{}, CLL {}, FALL {})",
            l6.max_display_mastering_luminance,
            l6.min_display_mastering_luminance,
            l6.max_content_light_level,
            l6.max_frame_average_light_level
        ));
    }
    if let Some(l9) = &spec.l9_primaries {
        let trimmed = l9.trim();
        if !trimmed.is_empty() {
            cfg.insert("level9".into(), json!(trimmed));
            changes_applied.push(format!("L9 primaries={trimmed}"));
        }
    }
    if let Some(l11) = spec.l11_content_type {
        cfg.insert(
            "level11".into(),
            json!({
                "content_type": l11,
                "whitepoint": 0,
                "reference_mode_flag": false,
            }),
        );
        changes_applied.push(format!("L11 content_type={l11}"));
    }
    if let Some(src_rpu) = &spec.source_rpu_for_levels {
        if !src_rpu.is_file() {
            return Err(HdrAnalysisError::InputNotFound(src_rpu.clone()));
        }
        if spec.copy_rpu_levels.is_empty() {
            return Err(HdrAnalysisError::InvalidSpec(
                "copy_rpu_levels must not be empty when source_rpu_for_levels is provided.".into(),
            ));
        }
        let abs_src = std::fs::canonicalize(src_rpu).unwrap_or_else(|_| src_rpu.clone());
        cfg.insert("source_rpu".into(), json!(abs_src.to_string_lossy().to_string()));
        cfg.insert("rpu_levels".into(), json!(spec.copy_rpu_levels));
        changes_applied.push(format!(
            "Copied levels {:?} from {}",
            spec.copy_rpu_levels,
            src_rpu.display()
        ));
    }
    if spec.allow_cmv4_transfer {
        cfg.insert("allow_cmv4_transfer".into(), json!(true));
        changes_applied.push("allow_cmv4_transfer=true".into());
    }
    if spec.add_cmv4_default_metadata {
        cfg.insert("add_cmv4_default_metadata".into(), json!(true));
        changes_applied.push("add_cmv4_default_metadata=true".into());
    }

    if cfg.is_empty() {
        return Err(HdrAnalysisError::InvalidSpec(
            "No RPU metadata edits were specified.".into(),
        ));
    }

    let cfg_path = work_dir.path().join("editor.json");
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&Value::Object(cfg))?)?;

    let part_out = part_path_for(&spec.output_path, "bin");
    let args = vec![
        "editor".to_string(),
        "-i".to_string(),
        source_rpu_path.to_string_lossy().to_string(),
        "-j".to_string(),
        cfg_path.to_string_lossy().to_string(),
        "-o".to_string(),
        part_out.to_string_lossy().to_string(),
    ];

    emit_progress(
        progress.as_ref(),
        "editing_rpu",
        "Applying RPU metadata edits with dovi_tool...",
        None,
        None,
        None,
    );
    if let Err(err) = run_tool_capture(dovi, ToolKind::DoviTool, &args, Some(work_dir.path())).await {
        let _ = std::fs::remove_file(&part_out);
        return Err(err);
    }

    let check_part = part_out.clone();
    let after_rpus = match tokio::task::spawn_blocking(move || parse_rpu_file(&check_part)).await {
        Ok(Ok(rpus)) => rpus,
        Ok(Err(e)) => {
            let _ = std::fs::remove_file(&part_out);
            return Err(HdrAnalysisError::RpuParseFailed(e.to_string()));
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part_out);
            return Err(HdrAnalysisError::RpuParseFailed(e.to_string()));
        }
    };
    let after = summarize_compact(&after_rpus);
    drop(after_rpus);

    if before.total_frames != after.total_frames {
        warnings.push(format!(
            "Frame count changed from {} to {}.",
            before.total_frames, after.total_frames
        ));
    }

    let output_size_bytes = std::fs::metadata(&part_out)?.len();
    atomic_commit_file(&part_out, &spec.output_path)?;

    Ok(RpuEditResult {
        input_path: spec.input_path.clone(),
        output_path: spec.output_path.clone(),
        output_size_bytes,
        before,
        after,
        changes_applied,
        warnings,
    })
}

/// Exports a high-resolution PNG luminance/trim chart via `dovi_tool plot` or `hdr10plus_tool plot` (VID-02).
pub async fn export_dynamic_hdr_plot(
    input_path: &Path,
    output_path: &Path,
    plot_kind: DynamicHdrPlotKind,
    target_nits: Option<u32>,
    toolchain: &ToolchainManager,
) -> Result<DynamicHdrPlotExportResult, HdrAnalysisError> {
    export_dynamic_hdr_plot_with_progress(
        input_path,
        output_path,
        plot_kind,
        target_nits,
        toolchain,
        None,
    )
    .await
}

/// Same as [`export_dynamic_hdr_plot`] with cached metadata reuse and an optional live progress callback.
pub async fn export_dynamic_hdr_plot_with_progress(
    input_path: &Path,
    output_path: &Path,
    plot_kind: DynamicHdrPlotKind,
    target_nits: Option<u32>,
    toolchain: &ToolchainManager,
    progress: Option<HdrProgressCallback>,
) -> Result<DynamicHdrPlotExportResult, HdrAnalysisError> {
    export_dynamic_hdr_plot_with_progress_cached(
        input_path,
        output_path,
        plot_kind,
        target_nits,
        toolchain,
        None,
        progress,
    )
    .await
}

/// Same as [`export_dynamic_hdr_plot_with_progress`] while reusing a shared `MediaGraphCache` when available.
pub async fn export_dynamic_hdr_plot_with_progress_cached(
    input_path: &Path,
    output_path: &Path,
    plot_kind: DynamicHdrPlotKind,
    target_nits: Option<u32>,
    toolchain: &ToolchainManager,
    graph_cache: Option<&MediaGraphCache>,
    progress: Option<HdrProgressCallback>,
) -> Result<DynamicHdrPlotExportResult, HdrAnalysisError> {
    if !input_path.is_file() {
        return Err(HdrAnalysisError::InputNotFound(input_path.to_path_buf()));
    }

    let tools = toolchain.resolve_paths();
    let part_out = part_path_for(output_path, "png");
    let mut warnings = Vec::new();

    match plot_kind {
        DynamicHdrPlotKind::Hdr10Plus => {
            let hdr_tool = tools
                .get(&ToolKind::Hdr10PlusTool)
                .ok_or(HdrAnalysisError::MissingTool(ToolKind::Hdr10PlusTool))?;
            let json_path = if is_hdr10plus_json_file(input_path) {
                input_path.to_path_buf()
            } else if let Some(cached) = cached_artifact_if_present(input_path, "hdr10plus", "json")
            {
                emit_progress(
                    progress.as_ref(),
                    "extracting_hdr10plus",
                    "Using cached HDR10+ metadata...",
                    Some(100.0),
                    None,
                    None,
                );
                cached
            } else {
                let mut dur = None;
                if progress.is_some() && !is_raw_hevc_file(input_path) {
                    emit_progress(
                        progress.as_ref(),
                        "probing",
                        "Inspecting container metadata...",
                        None,
                        None,
                        None,
                    );
                    if let Ok(graph) =
                        inspect_container_metadata(input_path, &tools, graph_cache).await
                    {
                        dur = graph.duration_ms.map(|ms| ms as f64 / 1000.0);
                    }
                }
                get_or_extract_hdr10plus_cached(input_path, &tools, dur, progress.as_ref(), None)
                    .await?
            };
            emit_progress(
                progress.as_ref(),
                "rendering_plot",
                "Rendering PNG chart...",
                None,
                None,
                None,
            );
            let args = vec![
                "plot".to_string(),
                json_path.to_string_lossy().to_string(),
                "-o".to_string(),
                part_out.to_string_lossy().to_string(),
            ];
            if let Err(err) = run_tool_capture(hdr_tool, ToolKind::Hdr10PlusTool, &args, None).await {
                let _ = std::fs::remove_file(&part_out);
                return Err(err);
            }
        }
        DynamicHdrPlotKind::DoviL1 | DynamicHdrPlotKind::DoviL2 | DynamicHdrPlotKind::DoviL8 => {
            let dovi = tools
                .get(&ToolKind::DoviTool)
                .ok_or(HdrAnalysisError::MissingTool(ToolKind::DoviTool))?;
            let rpu_path = if is_rpu_bin_file(input_path) {
                input_path.to_path_buf()
            } else if let Some(cached) = cached_artifact_if_present(input_path, "rpu", "bin") {
                emit_progress(
                    progress.as_ref(),
                    "extracting_rpu",
                    "Using cached Dolby Vision RPU...",
                    Some(100.0),
                    None,
                    None,
                );
                cached
            } else {
                let mut dur = None;
                if progress.is_some() && !is_raw_hevc_file(input_path) {
                    emit_progress(
                        progress.as_ref(),
                        "probing",
                        "Inspecting container metadata...",
                        None,
                        None,
                        None,
                    );
                    if let Ok(graph) =
                        inspect_container_metadata(input_path, &tools, graph_cache).await
                    {
                        dur = graph.duration_ms.map(|ms| ms as f64 / 1000.0);
                    }
                }
                get_or_extract_rpu_cached(input_path, &tools, dur, progress.as_ref(), None).await?
            };

            let mut args = vec![
                "plot".to_string(),
                rpu_path.to_string_lossy().to_string(),
                "-o".to_string(),
                part_out.to_string_lossy().to_string(),
            ];
            match plot_kind {
                DynamicHdrPlotKind::DoviL1 => {
                    args.push("--plot-type".to_string());
                    args.push("l1".to_string());
                }
                DynamicHdrPlotKind::DoviL2 => {
                    args.push("--plot-type".to_string());
                    args.push("l2".to_string());
                    if let Some(nits) = target_nits {
                        let snapped = snap_dovi_plot_target_nits(nits);
                        if snapped != nits {
                            warnings.push(format!(
                                "Requested L2 target_nits ({nits}) snapped to supported dovi_tool value ({snapped})."
                            ));
                        }
                        args.push("--target-nits".to_string());
                        args.push(snapped.to_string());
                    } else {
                        warnings.push("No target_nits specified for L2 plot; using dovi_tool default.".into());
                    }
                }
                DynamicHdrPlotKind::DoviL8 => {
                    args.push("--plot-type".to_string());
                    args.push("l8".to_string());
                    if let Some(nits) = target_nits {
                        let snapped = snap_dovi_plot_target_nits(nits);
                        if snapped != nits {
                            warnings.push(format!(
                                "Requested L8 target_nits ({nits}) snapped to supported dovi_tool value ({snapped})."
                            ));
                        }
                        args.push("--target-nits".to_string());
                        args.push(snapped.to_string());
                    } else {
                        warnings.push("No target_nits specified for L8 plot; using dovi_tool default.".into());
                    }
                }
                DynamicHdrPlotKind::Hdr10Plus => unreachable!(),
            }

            emit_progress(
                progress.as_ref(),
                "rendering_plot",
                "Rendering PNG chart...",
                None,
                None,
                None,
            );
            if let Err(err) = run_tool_capture(dovi, ToolKind::DoviTool, &args, None).await {
                let _ = std::fs::remove_file(&part_out);
                return Err(err);
            }
        }
    }

    let file_size_bytes = std::fs::metadata(&part_out)?.len();
    atomic_commit_file(&part_out, output_path)?;

    Ok(DynamicHdrPlotExportResult {
        input_path: input_path.to_path_buf(),
        output_path: output_path.to_path_buf(),
        plot_kind,
        file_size_bytes,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_12bit_to_nits_matches_st2084_reference_points() {
        assert!((pq_12bit_to_nits(0) - 0.0).abs() < 0.01);
        assert!((pq_12bit_to_nits(2081) - 100.0).abs() < 2.0);
        assert!((pq_12bit_to_nits(3079) - 1000.0).abs() < 10.0);
        assert!((pq_12bit_to_nits(3696) - 4000.0).abs() < 30.0);
        assert!((pq_12bit_to_nits(4095) - 10000.0).abs() < 5.0);
    }

    #[test]
    fn parses_declared_peak_nits_from_max_cll_and_mastering_display() {
        assert_eq!(parse_declared_peak_nits(Some(1240), None), Some(1240.0));
        assert_eq!(
            parse_declared_peak_nits(None, Some("G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(40000000,50)")),
            Some(4000.0)
        );
        assert_eq!(parse_declared_peak_nits(None, None), None);
    }

    #[test]
    fn analyzes_hdr10plus_json_dynamic_and_static() {
        let dynamic_json = r#"{
            "SceneInfo": [
                {"SceneId": 0, "LuminanceParameters": {"AverageRGB": 1200, "MaxScl": [8000, 7500, 7000], "DistributionMaxRGB": [{"Percentage": 99, "Percentile": 6000}]}},
                {"SceneId": 0, "LuminanceParameters": {"AverageRGB": 1400, "MaxScl": [9000, 8200, 7900], "DistributionMaxRGB": [{"Percentage": 99, "Percentile": 7000}]}},
                {"SceneId": 1, "LuminanceParameters": {"AverageRGB": 3000, "MaxScl": [18000, 17000, 16000], "DistributionMaxRGB": [{"Percentage": 99, "Percentile": 15000}]}}
            ]
        }"#;
        let stats = analyze_hdr10plus_json(dynamic_json, Some(24.0), 100).unwrap();
        assert_eq!(stats.total_frames, 3);
        assert_eq!(stats.scene_count, 2);
        assert!((stats.max_scl_peak_nits - 1800.0).abs() < 0.1);
        assert!(!stats.is_likely_static);

        let static_json = r#"{
            "SceneInfo": [
                {"SceneId": 0, "LuminanceParameters": {"AverageRGB": 1000, "MaxScl": [10000, 10000, 10000]}},
                {"SceneId": 0, "LuminanceParameters": {"AverageRGB": 1000, "MaxScl": [10000, 10000, 10000]}}
            ]
        }"#;
        let st = analyze_hdr10plus_json(static_json, None, 100).unwrap();
        assert!(st.is_likely_static);
    }

    #[test]
    fn snaps_dovi_plot_target_nits_to_supported_values() {
        assert_eq!(snap_dovi_plot_target_nits(100), 100);
        assert_eq!(snap_dovi_plot_target_nits(120), 100);
        assert_eq!(snap_dovi_plot_target_nits(250), 300);
        assert_eq!(snap_dovi_plot_target_nits(550), 600);
        assert_eq!(snap_dovi_plot_target_nits(950), 1000);
        assert_eq!(snap_dovi_plot_target_nits(1800), 2000);
        assert_eq!(snap_dovi_plot_target_nits(3800), 4000);
        assert_eq!(snap_dovi_plot_target_nits(10_000), 4000);
    }

    #[test]
    fn formats_level9_primaries_names() {
        assert_eq!(format_l9_primary(0), "DCI-P3 D65");
        assert_eq!(format_l9_primary(1), "BT.709");
        assert_eq!(format_l9_primary(2), "BT.2020");
        assert_eq!(format_l9_primary(255), "Custom");
    }

    #[test]
    fn cache_fingerprint_is_stable_kind_scoped_and_invalidates_on_size_change() {
        let dir = TempWorkDir::new("nexmux_hdrcache_fp").unwrap();
        let file = dir.path().join("sample.mkv");
        std::fs::write(&file, b"abcd").unwrap();

        let fp_rpu_1 = cache_fingerprint_hex(&file, "rpu").expect("fp rpu");
        let fp_rpu_2 = cache_fingerprint_hex(&file, "rpu").expect("fp rpu repeat");
        let fp_h10p = cache_fingerprint_hex(&file, "hdr10plus").expect("fp hdr10plus");

        assert_eq!(fp_rpu_1, fp_rpu_2);
        assert_ne!(fp_rpu_1, fp_h10p);

        std::fs::write(&file, b"abcdefg").unwrap();
        let fp_rpu_changed = cache_fingerprint_hex(&file, "rpu").expect("fp rpu changed");
        assert_ne!(fp_rpu_1, fp_rpu_changed);
    }

    #[test]
    fn prune_hdr_cache_dir_keeps_newest_and_protects_active_file() {
        let dir = TempWorkDir::new("nexmux_hdrcache_prune").unwrap();
        let mut files = Vec::new();
        for i in 0..4 {
            let p = dir.path().join(format!("item_{i}_rpu.bin"));
            std::fs::write(&p, format!("payload-{i}")).unwrap();
            std::thread::sleep(Duration::from_millis(25));
            files.push(p);
        }

        // Protect the oldest file and keep only 2 total entries (protect + newest 1).
        prune_hdr_cache_dir(dir.path(), 2, &files[0]);

        assert!(files[0].is_file(), "protected file must remain");
        assert!(files[3].is_file(), "newest file must remain");
        assert!(!files[1].exists(), "older unprotected file should be pruned");
        assert!(!files[2].exists(), "older unprotected file should be pruned");
    }

    #[tokio::test]
    async fn inspect_dynamic_hdr_stats_returns_cancelled_when_pre_cancelled() {
        let dir = TempWorkDir::new("nexmux_hdr_cancel").unwrap();
        let dummy = dir.path().join("sample.mkv");
        std::fs::write(&dummy, b"dummy").unwrap();
        let (_tx, rx) = tokio::sync::watch::channel(true);
        let tc = ToolchainManager::new(crate::toolchain::ToolchainConfig::default());
        let res = inspect_dynamic_hdr_stats_with_progress_cached_cancellable(
            &dummy,
            None,
            &tc,
            None,
            None,
            Some(rx),
        )
        .await;
        assert!(matches!(res, Err(HdrAnalysisError::Cancelled)));
    }
}
