use crate::error::AdapterError;
use nexusmuxer_protocol::{AutoCropResult, CropBox, ToolKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{debug, warn};

/// Automatically detects black bars in a video using FFmpeg + hardware decoding
/// (backward-compatible CUDA entry point), transparently falling back to CPU decoding.
pub async fn detect_crop(
    ffmpeg_bin: &Path,
    target: &Path,
    source_width: u32,
    source_height: u32,
    duration_ms: Option<u64>,
    prefer_cuda: bool,
) -> Result<AutoCropResult, AdapterError> {
    detect_crop_with_hwaccel(
        ffmpeg_bin,
        target,
        source_width,
        source_height,
        duration_ms,
        prefer_cuda.then_some("cuda"),
    )
    .await
}

/// Automatically detects black bars in a video using FFmpeg with an optional `-hwaccel`
/// backend (`"cuda"`, `"d3d11va"`, `"qsv"`, etc.), transparently falling back to CPU decoding
/// if hardware decoding fails or the codec is unsupported.
pub async fn detect_crop_with_hwaccel(
    ffmpeg_bin: &Path,
    target: &Path,
    source_width: u32,
    source_height: u32,
    duration_ms: Option<u64>,
    hwaccel: Option<&str>,
) -> Result<AutoCropResult, AdapterError> {
    detect_crop_for_stream(
        ffmpeg_bin,
        target,
        source_width,
        source_height,
        None,
        duration_ms,
        hwaccel,
    )
    .await
}

/// Automatically detects black bars in a video using FFmpeg with optional hardware decoding
/// and bit-depth-aware system-memory transfer (e.g. `p010le`/`nv12` for Intel QSV so `cropdetect`
/// can read decoded frames directly).
pub async fn detect_crop_for_stream(
    ffmpeg_bin: &Path,
    target: &Path,
    source_width: u32,
    source_height: u32,
    source_bit_depth: Option<u8>,
    duration_ms: Option<u64>,
    hwaccel: Option<&str>,
) -> Result<AutoCropResult, AdapterError> {
    let sample_points_sec = build_sample_timestamps(duration_ms);
    let mut warnings = Vec::new();
    let mut used_hwaccel: Option<String> = hwaccel.map(ToString::to_string);

    let mut rectangles: Vec<(u32, u32, u32, u32)> = Vec::new();

    if let Some(&first_sec) = sample_points_sec.first() {
        match sample_point(
            ffmpeg_bin,
            target,
            first_sec,
            used_hwaccel.as_deref(),
            source_bit_depth,
        )
        .await
        {
            Ok(mut found) => {
                rectangles.append(&mut found);
            }
            Err(err) if used_hwaccel.is_some() => {
                let accel = used_hwaccel.take().unwrap_or_default();
                warn!(
                    "Hardware decoding ({accel}) failed during crop-detect, falling back to CPU: {err}"
                );
                warnings.push(format!(
                    "Hardware decoding ({accel}) unusable on this stream ({err}); fell back to CPU decoding"
                ));
                let mut found =
                    sample_point(ffmpeg_bin, target, first_sec, None, source_bit_depth).await?;
                rectangles.append(&mut found);
            }
            Err(err) => {
                warnings.push(format!("Sample at {first_sec:.1}s skipped: {err}"));
            }
        }
    }

    if sample_points_sec.len() > 1 {
        let concurrency = if used_hwaccel.is_some() { 2 } else { 4 };
        let sem = Arc::new(Semaphore::new(concurrency));
        let mut set = JoinSet::new();
        let ffmpeg_owned: PathBuf = ffmpeg_bin.to_path_buf();
        let target_owned: PathBuf = target.to_path_buf();
        let hwaccel_owned = used_hwaccel.clone();

        for (idx, &sec) in sample_points_sec.iter().enumerate().skip(1) {
            let sem = Arc::clone(&sem);
            let ff = ffmpeg_owned.clone();
            let tgt = target_owned.clone();
            let accel = hwaccel_owned.clone();
            set.spawn(async move {
                let _permit = sem.acquire_owned().await.ok();
                let res = sample_point(&ff, &tgt, sec, accel.as_deref(), source_bit_depth).await;
                (idx, sec, res)
            });
        }

        let mut rest_results = Vec::with_capacity(sample_points_sec.len() - 1);
        while let Some(joined) = set.join_next().await {
            if let Ok(item) = joined {
                rest_results.push(item);
            }
        }
        rest_results.sort_by_key(|(idx, _, _)| *idx);

        for (_, sec, res) in rest_results {
            match res {
                Ok(mut found) => rectangles.append(&mut found),
                Err(err) => warnings.push(format!("Sample at {sec:.1}s skipped: {err}")),
            }
        }
    }

    // Filter out nearly-black frames (e.g. fade-to-black) to avoid over-cropping.
    let min_valid_w = source_width / 2;
    let min_valid_h = source_height / 2;
    let valid_rects: Vec<(u32, u32, u32, u32)> = rectangles
        .into_iter()
        .filter(|&(w, h, x, y)| {
            w >= min_valid_w
                && h >= min_valid_h
                && w <= source_width
                && h <= source_height
                && x + w <= source_width
                && y + h <= source_height
        })
        .collect();

    let used_cuda = used_hwaccel.as_deref() == Some("cuda");

    if valid_rects.is_empty() {
        warnings.push("No valid frames detected for crop; keeping full frame.".into());
        return Ok(AutoCropResult {
            source_width,
            source_height,
            active_width: source_width,
            active_height: source_height,
            crop: CropBox::default(),
            used_cuda,
            hwaccel_used: used_hwaccel,
            samples_analyzed: 0,
            warnings,
        });
    }

    // Compute the bounding envelope (union) of all valid samples to preserve wider scenes
    // (e.g. IMAX sequences or aspect ratio shifts, critical for Dolby Vision RPU L5).
    let mut min_x = source_width;
    let mut min_y = source_height;
    let mut max_x2 = 0u32;
    let mut max_y2 = 0u32;

    for &(w, h, x, y) in &valid_rects {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x2 = max_x2.max(x + w);
        max_y2 = max_y2.max(y + h);
    }

    // Conservatively round outward to even numbers (required for YUV 4:2:0 and RPU).
    let left = min_x & !1;
    let top = min_y & !1;
    let right_edge = (max_x2 + 1).min(source_width) & !1;
    let bottom_edge = (max_y2 + 1).min(source_height) & !1;

    let active_width = right_edge.saturating_sub(left).max(2);
    let active_height = bottom_edge.saturating_sub(top).max(2);
    let right = source_width.saturating_sub(left + active_width);
    let bottom = source_height.saturating_sub(top + active_height);

    Ok(AutoCropResult {
        source_width,
        source_height,
        active_width,
        active_height,
        crop: CropBox {
            top,
            bottom,
            left,
            right,
        },
        used_cuda,
        hwaccel_used: used_hwaccel,
        samples_analyzed: valid_rects.len(),
        warnings,
    })
}

fn build_sample_timestamps(duration_ms: Option<u64>) -> Vec<f64> {
    match duration_ms {
        Some(ms) if ms >= 30_000 => {
            let total_s = ms as f64 / 1000.0;
            vec![
                total_s * 0.15,
                total_s * 0.32,
                total_s * 0.50,
                total_s * 0.68,
                total_s * 0.85,
            ]
        }
        Some(ms) if ms >= 5_000 => vec![(ms as f64 / 1000.0) * 0.3],
        _ => vec![0.0],
    }
}

async fn sample_point(
    ffmpeg_bin: &Path,
    target: &Path,
    seek_sec: f64,
    hwaccel: Option<&str>,
    source_bit_depth: Option<u8>,
) -> Result<Vec<(u32, u32, u32, u32)>, AdapterError> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(["-hide_banner", "-v", "info"]);

    if let Some(accel) = hwaccel {
        cmd.args(["-hwaccel", accel]);
        if accel.eq_ignore_ascii_case("qsv") {
            // Intel QSV leaves decoded frames in QSV VRAM format by default, which breaks
            // CPU filters like `cropdetect`. Transfer cleanly to system memory at native depth.
            let sys_fmt = if source_bit_depth.unwrap_or(8) >= 10 {
                "p010le"
            } else {
                "nv12"
            };
            cmd.args(["-hwaccel_output_format", sys_fmt]);
        }
    }

    if seek_sec > 0.0 {
        cmd.args(["-ss", &format!("{seek_sec:.2}")]);
    }

    #[cfg(windows)]
    let null_sink = "NUL";
    #[cfg(not(windows))]
    let null_sink = "/dev/null";

    cmd.arg("-i")
        .arg(target)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "35",
            "-vf",
            "cropdetect=limit=24:round=2:reset=0",
            "-f",
            "null",
            null_sink,
        ]);

    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    debug!(
        "Starting crop-detect (hwaccel={}) at {seek_sec:.1}s",
        hwaccel.unwrap_or("cpu")
    );

    let output = tokio::time::timeout(Duration::from_secs(45), cmd.output())
        .await
        .map_err(|_| AdapterError::Timeout {
            tool: ToolKind::Ffmpeg,
        })?
        .map_err(|source| AdapterError::SpawnFailed {
            tool: ToolKind::Ffmpeg,
            source,
        })?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    let parsed = parse_cropdetect_lines(&stderr);

    if !output.status.success() && parsed.is_empty() {
        let tail: String = stderr
            .lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        return Err(AdapterError::NonZeroExit {
            tool: ToolKind::Ffmpeg,
            code: output.status.code(),
            stderr: tail,
        });
    }

    Ok(parsed)
}

fn parse_cropdetect_lines(stderr: &str) -> Vec<(u32, u32, u32, u32)> {
    let mut out = Vec::new();
    for line in stderr.lines() {
        let Some(idx) = line.find("crop=") else {
            continue;
        };
        let rest = &line[idx + 5..];
        let token = rest.split_whitespace().next().unwrap_or("");
        let mut parts = token.split(':');
        let (Some(w), Some(h), Some(x), Some(y)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let (Ok(w), Ok(h), Ok(x), Ok(y)) = (
            w.parse::<u32>(),
            h.parse::<u32>(),
            x.parse::<u32>(),
            y.parse::<u32>(),
        ) {
            out.push((w, h, x, y));
        }
    }
    out
}