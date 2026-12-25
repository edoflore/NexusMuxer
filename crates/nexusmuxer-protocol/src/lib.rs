pub mod events;
pub mod hardware;
pub mod hdr;
pub mod ipc;
pub mod job;
pub mod media;
pub mod toolchain;

pub use events::*;
pub use hardware::*;
pub use hdr::*;
pub use ipc::*;
pub use job::*;
pub use media::*;
pub use toolchain::*;

/// Version of the shared IPC schema between back-end and GUI.
pub const PROTOCOL_VERSION: &str = "1.10.0";

/// Standard Windows Named Pipe path for GUI communication.
pub const IPC_NAMED_PIPE: &str = r"\\.\pipe\nexusmuxer-ipc";

/// Windows session mutex name shared with Inno Setup (`AppMutex`).
pub const APP_MUTEX_NAME: &str = "NexusMuxerAppMutex";

/// Session mutex held by the desktop GUI for its entire lifetime so the installer
/// (Inno Setup `AppMutex` + `[Code]`) detects an open window, not just the daemon.
pub const GUI_MUTEX_NAME: &str = "NexusMuxerGuiMutex";

/// Standard prefix for temporary job folders inside the scratch directory.
pub const SCRATCH_JOB_PREFIX: &str = "nexmux_job_";
