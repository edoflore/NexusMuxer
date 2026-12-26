#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Optional detailed live metrics emitted alongside `JobEvent::NodeProgress`
/// (populated primarily by video encoders such as FFmpeg, NVEncC64, QSVEncC64, VCEEncC64, and vspipe).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct NodeTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
    /// Realtime speed multiplier (e.g. `0.59` for `0.59x`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_frame: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_frames: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_kbps: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub est_output_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
    /// Quantizer / quality readout reported by the encoder (e.g. FFmpeg `q=28.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<f32>,
}

impl NodeTelemetry {
    pub fn is_empty(&self) -> bool {
        self.fps.is_none()
            && self.speed.is_none()
            && self.current_frame.is_none()
            && self.total_frames.is_none()
            && self.bitrate_kbps.is_none()
            && self.output_size_bytes.is_none()
            && self.est_output_size_bytes.is_none()
            && self.processed_ms.is_none()
            && self.total_ms.is_none()
            && self.quality.is_none()
    }
}

/// Real-time events emitted by the back-end to the GUI during a job.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum JobEvent {
    JobStarted {
        job_id: String,
        total_nodes: usize,
    },
    NodeStarted {
        job_id: String,
        node_id: String,
        label: String,
        reused_from_cache: bool,
    },
    NodeProgress {
        job_id: String,
        node_id: String,
        percent: f32,
        throughput_mb_s: Option<f32>,
        eta_seconds: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        telemetry: Option<NodeTelemetry>,
    },
    NodeCompleted {
        job_id: String,
        node_id: String,
        elapsed_ms: u64,
    },
    LogLine {
        job_id: String,
        node_id: Option<String>,
        level: LogLevel,
        message: String,
    },
    JobFinished {
        job_id: String,
        status: JobTerminalStatus,
        output_path: Option<PathBuf>,
        elapsed_ms: u64,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum JobTerminalStatus {
    Succeeded,
    Failed,
    Cancelled,
}