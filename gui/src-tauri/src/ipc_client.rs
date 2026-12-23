use nexusmuxer_protocol::{
    IpcMessage, IpcMethod, IpcRequest, IpcResult, JobQueueStatus, IPC_NAMED_PIPE, PROTOCOL_VERSION,
};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::windows::named_pipe::ClientOptions;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub struct DaemonConnectionInfo {
    pub connected: bool,
    pub protocol_version: String,
    pub daemon_version: String,
    pub pipe_name: String,
    pub spawned_by_gui: bool,
    pub daemon_exe: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IpcCommandError {
    pub code: i32,
    pub message: String,
    pub details: Option<serde_json::Value>,
}

impl IpcCommandError {
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: -32000,
            message: message.into(),
            details: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonStatusEvent {
    pub connected: bool,
    pub message: Option<String>,
}

type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<IpcResult, IpcCommandError>>>>>;

struct ActiveConnection {
    id: u64,
    tx: mpsc::UnboundedSender<String>,
    pending: PendingMap,
    info: DaemonConnectionInfo,
    reader_task: tokio::task::JoinHandle<()>,
    writer_task: tokio::task::JoinHandle<()>,
}

impl ActiveConnection {
    fn abort_tasks(&self) {
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

pub struct IpcClientManager {
    conn: Arc<Mutex<Option<ActiveConnection>>>,
    owned_daemon: Mutex<Option<Child>>,
    daemon_exe_used: Mutex<Option<PathBuf>>,
    connect_lock: Mutex<()>,
    next_conn_id: AtomicU64,
}

impl Default for IpcClientManager {
    fn default() -> Self {
        Self {
            conn: Arc::new(Mutex::new(None)),
            owned_daemon: Mutex::new(None),
            daemon_exe_used: Mutex::new(None),
            connect_lock: Mutex::new(()),
            next_conn_id: AtomicU64::new(1),
        }
    }
}

impl IpcClientManager {
    pub async fn connect_or_start(
        &self,
        app: &AppHandle,
    ) -> Result<DaemonConnectionInfo, IpcCommandError> {
        let _guard = self.connect_lock.lock().await;

        if let Some(info) = self.try_existing_connection().await {
            return Ok(info);
        }

        // 1. Try connecting to an already running daemon on the Named Pipe
        if let Ok(active) = self.open_and_handshake(app, false, None).await {
            let info = active.info.clone();
            *self.conn.lock().await = Some(active);
            let _ = app.emit(
                "nexusmuxer://daemon-status",
                DaemonStatusEvent {
                    connected: true,
                    message: None,
                },
            );
            return Ok(info);
        }

        // 2. Spawn the daemon in the background with CREATE_NO_WINDOW
        let daemon_exe = find_nexusmuxer_exe().ok_or_else(|| {
            IpcCommandError::internal(
                "Unable to locate the back-end engine (nexusmuxer.exe). Reinstall NexusMuxer or verify that the 'bin' folder was not removed or quarantined by antivirus software.",
            )
        })?;
        let tools_dir = find_tools_dir();

        let mut cmd = Command::new(&daemon_exe);
        if let Some(dir) = &tools_dir {
            cmd.arg("--tools-dir").arg(dir);
        }
        cmd.args([
            "serve",
            "--max-parallel-cpu",
            "2",
            "--max-concurrent-jobs",
            "1",
        ]);
        // The daemon automatically shuts down (if idle) when this GUI exits, even on crash.
        cmd.arg("--parent-pid").arg(std::process::id().to_string());
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());

        #[cfg(windows)]
        cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

        let child = cmd.spawn().map_err(|e| {
            IpcCommandError::internal(format!(
                "Failed to launch daemon '{}': {e}",
                daemon_exe.display()
            ))
        })?;

        *self.owned_daemon.lock().await = Some(child);
        *self.daemon_exe_used.lock().await = Some(daemon_exe.clone());

        // 3. Wait for the Named Pipe to become available and respond to ping
        let mut last_err = String::from("Timed out waiting for Named Pipe startup");
        for attempt in 0..45 {
            {
                let mut child_guard = self.owned_daemon.lock().await;
                if let Some(child) = child_guard.as_mut() {
                    if let Ok(Some(status)) = child.try_wait() {
                        *child_guard = None;
                        return Err(IpcCommandError::internal(format!(
                            "Daemon '{}' exited prematurely (exit {status}).",
                            daemon_exe.display()
                        )));
                    }
                }
            }

            match self
                .open_and_handshake(app, true, Some(daemon_exe.display().to_string()))
                .await
            {
                Ok(active) => {
                    let info = active.info.clone();
                    *self.conn.lock().await = Some(active);
                    let _ = app.emit(
                        "nexusmuxer://daemon-status",
                        DaemonStatusEvent {
                            connected: true,
                            message: None,
                        },
                    );
                    return Ok(info);
                }
                Err(e) => {
                    last_err = e.message;
                    let delay_ms = if attempt < 10 { 30 } else { 100 };
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
            }
        }

        Err(IpcCommandError::internal(format!(
            "Failed to connect to Named Pipe '{}' after starting daemon: {last_err}",
            IPC_NAMED_PIPE
        )))
    }

    pub async fn reconnect(
        &self,
        app: &AppHandle,
    ) -> Result<DaemonConnectionInfo, IpcCommandError> {
        self.disconnect_current().await;
        self.connect_or_start(app).await
    }

    pub async fn call(
        &self,
        app: &AppHandle,
        method: IpcMethod,
    ) -> Result<IpcResult, IpcCommandError> {
        let mut attempted_reconnect = false;

        loop {
            if self.conn.lock().await.is_none() {
                self.connect_or_start(app).await?;
            }

            let req_id = Uuid::new_v4().to_string();
            let req = IpcRequest {
                id: req_id.clone(),
                method: method.clone(),
            };
            let payload = serde_json::to_string(&req).map_err(|e| {
                IpcCommandError::internal(format!("Failed to serialize IPC request: {e}"))
            })?;

            let rx = {
                let guard = self.conn.lock().await;
                let Some(active) = guard.as_ref() else {
                    if !attempted_reconnect {
                        attempted_reconnect = true;
                        continue;
                    }
                    return Err(IpcCommandError::internal("IPC connection unavailable"));
                };
                let (tx_one, rx_one) = oneshot::channel();
                active.pending.lock().await.insert(req_id.clone(), tx_one);
                if active.tx.send(payload).is_err() {
                    active.pending.lock().await.remove(&req_id);
                    drop(guard);
                    self.disconnect_current().await;
                    if !attempted_reconnect {
                        attempted_reconnect = true;
                        continue;
                    }
                    return Err(IpcCommandError::internal(
                        "Named Pipe write channel closed",
                    ));
                }
                rx_one
            };

            let recv_res = match request_timeout(&method) {
                Some(limit) => match tokio::time::timeout(limit, rx).await {
                    Ok(inner) => inner,
                    Err(_) => {
                        if let Some(active) = self.conn.lock().await.as_ref() {
                            active.pending.lock().await.remove(&req_id);
                        }
                        return Err(IpcCommandError::internal(format!(
                            "IPC daemon response timed out ({}s)",
                            limit.as_secs()
                        )));
                    }
                },
                None => rx.await,
            };

            match recv_res {
                Ok(res) => return res,
                Err(_) => {
                    self.disconnect_current().await;
                    if !attempted_reconnect {
                        attempted_reconnect = true;
                        continue;
                    }
                    return Err(IpcCommandError::internal(
                        "Daemon connection dropped during request",
                    ));
                }
            }
        }
    }

    pub async fn shutdown_owned_daemon_if_idle(&self, force: bool) -> Result<bool, String> {
        let has_owned = self.owned_daemon.lock().await.is_some();
        if !has_owned {
            return Ok(false);
        }

        if !force {
            if let Some(has_active) = self.has_active_jobs().await {
                if has_active {
                    return Ok(false);
                }
            }
        }

        self.disconnect_current().await;
        let mut child_guard = self.owned_daemon.lock().await;
        if let Some(mut child) = child_guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Ok(true);
        }
        Ok(false)
    }

    async fn has_active_jobs(&self) -> Option<bool> {
        let req_id = Uuid::new_v4().to_string();
        let req = IpcRequest {
            id: req_id.clone(),
            method: IpcMethod::ListJobs,
        };
        let payload = serde_json::to_string(&req).ok()?;
        let rx = {
            let guard = self.conn.lock().await;
            let active = guard.as_ref()?;
            let (tx_one, rx_one) = oneshot::channel();
            active.pending.lock().await.insert(req_id, tx_one);
            active.tx.send(payload).ok()?;
            rx_one
        };
        let res = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .ok()?
            .ok()?
            .ok()?;
        match res {
            IpcResult::JobsList(list) => Some(list.iter().any(|j| {
                matches!(
                    j.status,
                    JobQueueStatus::Queued | JobQueueStatus::Running
                )
            })),
            _ => None,
        }
    }

    async fn try_existing_connection(&self) -> Option<DaemonConnectionInfo> {
        let req_id = Uuid::new_v4().to_string();
        let req = IpcRequest {
            id: req_id.clone(),
            method: IpcMethod::Ping,
        };
        let payload = serde_json::to_string(&req).ok()?;

        let (rx, base_info) = {
            let guard = self.conn.lock().await;
            let active = guard.as_ref()?;
            let (tx_one, rx_one) = oneshot::channel();
            active.pending.lock().await.insert(req_id, tx_one);
            if active.tx.send(payload).is_err() {
                return None;
            }
            (rx_one, active.info.clone())
        };

        if let Ok(Ok(Ok(IpcResult::Pong { .. }))) =
            tokio::time::timeout(Duration::from_secs(2), rx).await
        {
            return Some(base_info);
        }

        self.disconnect_current().await;
        None
    }

    async fn disconnect_current(&self) {
        if let Some(old) = self.conn.lock().await.take() {
            old.abort_tasks();
        }
    }

    async fn open_and_handshake(
        &self,
        app: &AppHandle,
        spawned_by_gui: bool,
        daemon_exe: Option<String>,
    ) -> Result<ActiveConnection, IpcCommandError> {
        let client = ClientOptions::new()
            .open(IPC_NAMED_PIPE)
            .map_err(|e| IpcCommandError::internal(format!("Named Pipe not ready: {e}")))?;

        let (reader, mut writer) = tokio::io::split(client);
        let mut lines = BufReader::new(reader).lines();

        let ping_id = Uuid::new_v4().to_string();
        let ping_req = IpcRequest {
            id: ping_id.clone(),
            method: IpcMethod::Ping,
        };
        let mut ping_line = serde_json::to_string(&ping_req)
            .map_err(|e| IpcCommandError::internal(e.to_string()))?;
        ping_line.push('\n');

        writer
            .write_all(ping_line.as_bytes())
            .await
            .map_err(|e| IpcCommandError::internal(format!("Failed to write ping: {e}")))?;
        writer
            .flush()
            .await
            .map_err(|e| IpcCommandError::internal(format!("Failed to flush ping: {e}")))?;

        let (protocol_version, daemon_version, pipe_name) = loop {
            let line = tokio::time::timeout(Duration::from_secs(3), lines.next_line())
                .await
                .map_err(|_| IpcCommandError::internal("Ping response timed out"))?
                .map_err(|e| IpcCommandError::internal(format!("Failed to read ping response: {e}")))?
                .ok_or_else(|| {
                    IpcCommandError::internal("Daemon closed the pipe before sending pong")
                })?;

            let msg: IpcMessage = serde_json::from_str(&line).map_err(|e| {
                IpcCommandError::internal(format!("Invalid NDJSON ping response: {e}"))
            })?;

            match msg {
                IpcMessage::Response {
                    id,
                    result:
                        IpcResult::Pong {
                            protocol_version,
                            daemon_version,
                            pipe_name,
                        },
                } if id == ping_id => break (protocol_version, daemon_version, pipe_name),
                IpcMessage::Event { event } => {
                    let _ = app.emit("nexusmuxer://job-event", &event);
                }
                IpcMessage::Error {
                    id,
                    code,
                    message,
                    details,
                } if id == ping_id => {
                    return Err(IpcCommandError {
                        code,
                        message,
                        details,
                    });
                }
                _ => {}
            }
        };

        if protocol_version != PROTOCOL_VERSION {
            return Err(IpcCommandError::internal(format!(
                "Incompatible protocol version: daemon v{protocol_version}, GUI requires v{PROTOCOL_VERSION}"
            )));
        }

        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));

        let writer_task = tokio::spawn(async move {
            let mut buf_writer = BufWriter::with_capacity(16 * 1024, writer);
            while let Some(first) = out_rx.recv().await {
                let mut write_failed = false;
                let mut next = Some(first);
                while let Some(line) = next {
                    if buf_writer.write_all(line.as_bytes()).await.is_err()
                        || buf_writer.write_all(b"\n").await.is_err()
                    {
                        write_failed = true;
                        break;
                    }
                    next = out_rx.try_recv().ok();
                }
                if write_failed || buf_writer.flush().await.is_err() {
                    break;
                }
            }
        });

        let pending_reader = Arc::clone(&pending);
        let conn_ref = Arc::clone(&self.conn);
        let app_handle = app.clone();
        let reader_task = tokio::spawn(async move {
            let disconnect_reason: Option<String>;
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(msg) = serde_json::from_str::<IpcMessage>(trimmed) {
                            match msg {
                                IpcMessage::Response { id, result } => {
                                    if let Some(tx) = pending_reader.lock().await.remove(&id) {
                                        let _ = tx.send(Ok(result));
                                    }
                                }
                                IpcMessage::Error {
                                    id,
                                    code,
                                    message,
                                    details,
                                } => {
                                    if let Some(tx) = pending_reader.lock().await.remove(&id) {
                                        let _ = tx.send(Err(IpcCommandError {
                                            code,
                                            message,
                                            details,
                                        }));
                                    }
                                }
                                IpcMessage::Event { event } => {
                                    let _ = app_handle.emit("nexusmuxer://job-event", &event);
                                }
                                IpcMessage::AnalysisProgress { progress } => {
                                    let _ = app_handle.emit("nexusmuxer://analysis-progress", &progress);
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        disconnect_reason = Some("Named Pipe connection closed by daemon".into());
                        break;
                    }
                    Err(e) => {
                        disconnect_reason = Some(format!("Named Pipe read error: {e}"));
                        break;
                    }
                }
            }

            let mut pend = pending_reader.lock().await;
            for (_, tx) in pend.drain() {
                let _ = tx.send(Err(IpcCommandError::internal(
                    disconnect_reason
                        .clone()
                        .unwrap_or_else(|| "Disconnected".into()),
                )));
            }
            drop(pend);

            let mut guard = conn_ref.lock().await;
            if guard.as_ref().is_some_and(|c| c.id == conn_id) {
                *guard = None;
                let _ = app_handle.emit(
                    "nexusmuxer://daemon-status",
                    DaemonStatusEvent {
                        connected: false,
                        message: disconnect_reason,
                    },
                );
            }
        });

        let daemon_exe_resolved = match daemon_exe {
            Some(p) => Some(p),
            None => self
                .daemon_exe_used
                .lock()
                .await
                .as_ref()
                .map(|p| p.display().to_string())
                .or_else(|| find_nexusmuxer_exe().map(|p| p.display().to_string())),
        };

        let info = DaemonConnectionInfo {
            connected: true,
            protocol_version,
            daemon_version,
            pipe_name,
            spawned_by_gui,
            daemon_exe: daemon_exe_resolved,
        };

        Ok(ActiveConnection {
            id: conn_id,
            tx: out_tx,
            pending,
            info,
            reader_task,
            writer_task,
        })
    }
}

fn find_nexusmuxer_exe() -> Option<PathBuf> {
    let mut candidates = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("bin").join("nexusmuxer.exe"));
            candidates.push(dir.join("nexusmuxer.exe"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("bin").join("nexusmuxer.exe"));
                candidates.push(parent.join("target").join("release").join("nexusmuxer.exe"));
                candidates.push(parent.join("target").join("debug").join("nexusmuxer.exe"));
            }
            // From gui/src-tauri/target/{debug|release}/nexusmuxer-gui.exe walk up to repository root
            if let Some(repo_root) = dir
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
            {
                candidates.push(repo_root.join("target").join("release").join("nexusmuxer.exe"));
                candidates.push(repo_root.join("target").join("debug").join("nexusmuxer.exe"));
            }
        }
    }

    for local in nexusmuxer_win32::default_install_dirs() {
        candidates.push(local.join("bin").join("nexusmuxer.exe"));
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("nexusmuxer.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    None
}

fn find_tools_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("tools"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("tools"));
            }
            if let Some(repo_root) = dir
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
            {
                candidates.push(repo_root.join("tools"));
            }
        }
    }

    for local in nexusmuxer_win32::default_install_dirs() {
        candidates.push(local.join("tools"));
    }

    candidates.into_iter().find(|p| p.is_dir())
}

fn request_timeout(method: &IpcMethod) -> Option<Duration> {
    match method {
        IpcMethod::InspectDynamicHdrStats { .. }
        | IpcMethod::InspectDvFel { .. }
        | IpcMethod::EditRpuMetadata { .. }
        | IpcMethod::ExportDynamicHdrPlot { .. }
        | IpcMethod::SubmitBatch { .. } => None,
        _ => Some(Duration::from_secs(300)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexusmuxer_protocol::{DynamicHdrPlotKind, RpuStudioEditSpec};

    #[test]
    fn long_running_ipc_methods_have_no_wall_clock_timeout() {
        assert_eq!(
            request_timeout(&IpcMethod::InspectDynamicHdrStats {
                path: PathBuf::from("movie.mkv"),
                max_points: None,
            }),
            None
        );
        assert_eq!(
            request_timeout(&IpcMethod::InspectDvFel {
                path: PathBuf::from("movie.mkv"),
                deep_scan: true,
                pixel_verify: false,
            }),
            None
        );
        assert_eq!(
            request_timeout(&IpcMethod::EditRpuMetadata {
                spec: RpuStudioEditSpec {
                    input_path: PathBuf::from("movie.mkv"),
                    output_path: PathBuf::from("out_RPU.bin"),
                    mode: None,
                    remove_cmv4: false,
                    remove_mapping: false,
                    crop_l5: false,
                    drop_l5: false,
                    source_rpu_for_levels: None,
                    copy_rpu_levels: Vec::new(),
                    allow_cmv4_transfer: false,
                    add_cmv4_default_metadata: false,
                    l6: None,
                    l9_primaries: None,
                    l11_content_type: None,
                },
            }),
            None
        );
        assert_eq!(
            request_timeout(&IpcMethod::ExportDynamicHdrPlot {
                input_path: PathBuf::from("movie.mkv"),
                output_path: PathBuf::from("plot.png"),
                plot_kind: DynamicHdrPlotKind::DoviL1,
                target_nits: None,
            }),
            None
        );
        assert_eq!(
            request_timeout(&IpcMethod::SubmitBatch {
                input_dir: PathBuf::from("in"),
                output_dir: PathBuf::from("out"),
                preset_id: "default".into(),
                recursive: false,
                extensions: None,
                preferred_languages: None,
                scratch_dir: None,
                max_parallel_cpu: None,
                max_parallel_gpu: None,
                enable_streaming_pipe: None,
            }),
            None
        );
    }

    #[test]
    fn fast_ipc_methods_keep_300s_timeout() {
        assert_eq!(request_timeout(&IpcMethod::Ping), Some(Duration::from_secs(300)));
        assert_eq!(
            request_timeout(&IpcMethod::Probe {
                path: PathBuf::from("movie.mkv"),
            }),
            Some(Duration::from_secs(300))
        );
    }
}
