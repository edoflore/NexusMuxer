use nexusmuxer_protocol::ToolKind;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("Failed to spawn {tool:?}: {source}")]
    SpawnFailed {
        tool: ToolKind,
        #[source]
        source: std::io::Error,
    },

    #[error("Timed out while running {tool:?}")]
    Timeout { tool: ToolKind },

    #[error("{tool:?} exited with code {code:?}: {stderr}")]
    NonZeroExit {
        tool: ToolKind,
        code: Option<i32>,
        stderr: String,
    },

    #[error("Invalid JSON output from {tool:?}: {source}")]
    InvalidJson {
        tool: ToolKind,
        #[source]
        source: serde_json::Error,
    },
}