#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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