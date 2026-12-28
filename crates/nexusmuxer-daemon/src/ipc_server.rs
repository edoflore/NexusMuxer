use anyhow::Result;
use nexusmuxer_adapters::crop;
use nexusmuxer_core::batch::BatchScanner;
use nexusmuxer_core::hardware::HardwareProber;
use nexusmuxer_core::hdr_analysis::{
    edit_rpu_metadata_with_progress_cached, export_dynamic_hdr_plot_with_progress_cached,
    inspect_dv_fel_with_progress_cached, inspect_dynamic_hdr_stats_with_progress_cached_cancellable,
    HdrAnalysisError, HdrProgressCallback,
};
use nexusmuxer_core::inspector::{MediaGraphCache, MediaInspector};
use nexusmuxer_core::presets::{CustomPresetStore, PresetApplyOptions, RuleEngine};
use nexusmuxer_core::queue::{JobManager, SubmitJobError};
use nexusmuxer_core::runner::JobRunner;
use nexusmuxer_core::scratch::{
    resolve_unique_dir_path, resolve_unique_file_path, resolve_unique_job_output,
};
use nexusmuxer_core::toolchain::{ToolchainConfig, ToolchainManager};
use nexusmuxer_protocol::{
    AnalysisProgressEvent, HardwareCapabilities, IpcMessage, IpcMethod, IpcRequest, IpcResult,
    JobQueueStatus, ToolKind, TrackDetails, APP_MUTEX_NAME, PROTOCOL_VERSION,
};
use nexusmuxer_win32::{CurrentUserPipeSecurity, Win32AppMutex};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::{mpsc, RwLock};
use tracing::{debug, info, warn};

pub struct IpcServerState {
    pub tc_config: ToolchainConfig,
    pub scratch_root: PathBuf,
    pub pipe_name: String,
    pub job_manager: JobManager,
    pub preset_store: CustomPresetStore,
    pub tool_paths: Arc<RwLock<HashMap<ToolKind, PathBuf>>>,
    pub graph_cache: Arc<MediaGraphCache>,
    pub hardware_cache: Arc<RwLock<Option<HardwareCapabilities>>>,
    pub hardware_probe_lock: Arc<tokio::sync::Mutex<()>>,
    pub active_analyses: Arc<tokio::sync::Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>>,
}

impl IpcServerState {
    pub fn new(
        tc_config: ToolchainConfig,
        scratch_root: PathBuf,
        pipe_name: String,
        max_parallel_cpu: usize,
        max_parallel_gpu: Option<usize>,
        max_concurrent_jobs: usize,
    ) -> Self {
        let paths = ToolchainManager::new(tc_config.clone()).resolve_paths();
        let tool_paths = Arc::new(RwLock::new(paths.clone()));
        let graph_cache = Arc::new(MediaGraphCache::new());
        let hardware_cache = Arc::new(RwLock::new(None));
        let job_manager = JobManager::new(
            paths,
            scratch_root.clone(),
            max_parallel_cpu,
            max_parallel_gpu,
            max_concurrent_jobs,
        )
        .with_shared_caches(
            Arc::clone(&tool_paths),
            Arc::clone(&graph_cache),
            Arc::clone(&hardware_cache),
        );
        Self {
            tc_config,
            scratch_root,
            pipe_name,
            job_manager,
            preset_store: CustomPresetStore::default(),
            tool_paths,
            graph_cache,
            hardware_cache,
            hardware_probe_lock: Arc::new(tokio::sync::Mutex::new(())),
            active_analyses: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        }
    }
}

fn spawn_hardware_warmup(state: &Arc<IpcServerState>) {
    let st = Arc::clone(state);
    tokio::spawn(async move {
        let paths = st.tool_paths.read().await.clone();
        let _ = get_or_probe_hardware(&st, &paths, false).await;
    });
}

/// Starts the IPC server in `--stdio` mode (NDJSON over stdin/stdout).
pub async fn serve_stdio(state: Arc<IpcServerState>) -> Result<()> {
    info!("Starting NexusMuxer IPC Server in STDIO mode (protocol v{PROTOCOL_VERSION})");
    let _app_mutex = Win32AppMutex::acquire(APP_MUTEX_NAME).ok();
    spawn_hardware_warmup(&state);
    let reader = tokio::io::stdin();
    let writer = tokio::io::stdout();
    handle_connection(reader, writer, state).await;
    Ok(())
}

/// Creates a Windows Named Pipe instance protected by a current-user-only DACL
/// (`CurrentUserPipeSecurity`) with remote clients explicitly rejected.
#[cfg(windows)]
fn create_secured_pipe(
    pipe_name: &str,
    first_instance: bool,
    sec: &CurrentUserPipeSecurity,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut sa = sec.security_attributes();
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance)
        .reject_remote_clients(true);
    // SAFETY: `sa` points to a valid SECURITY_DESCRIPTOR owned by `sec` for the duration of this call.
    unsafe {
        opts.create_with_security_attributes_raw(
            pipe_name,
            std::ptr::addr_of_mut!(sa).cast::<std::ffi::c_void>(),
        )
    }
}

/// Starts the Windows Named Pipe IPC server (`\\.\pipe\nexusmuxer-ipc`), acquiring
/// the session `AppMutex` and accepting concurrent GUI connections until Ctrl+C.
///
/// When `parent_pid` is specified (daemon spawned by the GUI), the daemon automatically shuts down
/// once the owning GUI has exited (including via crash or forced kill), no clients are connected,
/// and no jobs are queued or running — preventing hidden orphan daemons from blocking
/// the installer/uninstaller via `AppMutex`.
#[cfg(windows)]
pub async fn serve_named_pipe(state: Arc<IpcServerState>, parent_pid: Option<u32>) -> Result<()> {
    use anyhow::Context;
    use nexusmuxer_win32::Win32ProcessWatch;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let app_mutex = Win32AppMutex::acquire(APP_MUTEX_NAME)?;
    if app_mutex.already_exists() {
        warn!("Another NexusMuxer daemon instance already holds mutex '{APP_MUTEX_NAME}'.");
    }

    // None = no owner (manually started daemon); Some(None) = GUI already unreachable.
    let parent_watch: Option<Option<Win32ProcessWatch>> = parent_pid.map(|pid| {
        match Win32ProcessWatch::open(pid) {
            Ok(w) => {
                info!("Daemon bound to owning GUI process PID {pid} (auto-shutdown when idle)");
                Some(w)
            }
            Err(e) => {
                warn!("Owning GUI process PID {pid} is not observable ({e}): treating as exited");
                None
            }
        }
    });
    let parent_exited = || match &parent_watch {
        None => false,
        Some(None) => true,
        Some(Some(w)) => w.has_exited(),
    };
    let active_clients = Arc::new(AtomicUsize::new(0));
    let mut orphan_tick = tokio::time::interval(Duration::from_secs(5));
    orphan_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let pipe_sec = CurrentUserPipeSecurity::new()
        .context("Failed to build Named Pipe ACL for current user")?;
    let pipe_name = state.pipe_name.clone();
    info!(
        "NexusMuxer IPC Daemon listening on Named Pipe: {pipe_name} (protocol v{PROTOCOL_VERSION}, current-user DACL, PIPE_REJECT_REMOTE_CLIENTS enabled)"
    );
    eprintln!("NexusMuxer IPC Daemon ready on {pipe_name} (press Ctrl+C to stop)");

    let mut server = create_secured_pipe(&pipe_name, true, &pipe_sec)?;
    spawn_hardware_warmup(&state);

    loop {
        tokio::select! {
            res = server.connect() => {
                res?;
                let connected = server;
                server = create_secured_pipe(&pipe_name, false, &pipe_sec)?;
                let st = Arc::clone(&state);
                let clients = Arc::clone(&active_clients);
                clients.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    info!("New GUI client connected on Named Pipe");
                    let (r, w) = tokio::io::split(connected);
                    handle_connection(r, w, st).await;
                    clients.fetch_sub(1, Ordering::SeqCst);
                    info!("GUI client disconnected from Named Pipe");
                });
            }
            _ = orphan_tick.tick(), if parent_watch.is_some() => {
                if parent_exited()
                    && active_clients.load(Ordering::SeqCst) == 0
                    && !has_pending_jobs(&state).await
                {
                    info!("Owning GUI exited, no clients connected, and no active jobs: shutting down daemon automatically");
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                info!("Received Ctrl+C: shutting down NexusMuxer IPC Daemon...");
                break;
            }
        }
    }

    drop(app_mutex);
    Ok(())
}

/// True if the global queue contains any queued or running jobs.
#[cfg(windows)]
async fn has_pending_jobs(state: &IpcServerState) -> bool {
    state
        .job_manager
        .list_jobs()
        .await
        .iter()
        .any(|j| matches!(j.status, JobQueueStatus::Queued | JobQueueStatus::Running))
}

#[cfg(not(windows))]
pub async fn serve_named_pipe(_state: Arc<IpcServerState>, _parent_pid: Option<u32>) -> Result<()> {
    anyhow::bail!("Windows Named Pipes are only available on Windows x64 targets; use `--stdio`.")
}

/// Built-in diagnostic client to verify from the terminal that the Named Pipe responds to `ping`.
#[cfg(windows)]
pub async fn ping_named_pipe(pipe_name: &str) -> Result<IpcMessage> {
    use tokio::net::windows::named_pipe::ClientOptions;

    let client = ClientOptions::new().open(pipe_name)?;
    let (r, mut w) = tokio::io::split(client);

    let req = IpcRequest {
        id: "ping-1".into(),
        method: IpcMethod::Ping,
    };
    let mut payload = serde_json::to_string(&req)?;
    payload.push('\n');
    w.write_all(payload.as_bytes()).await?;
    w.flush().await?;

    let mut lines = BufReader::new(r).lines();
    let Some(line) = lines.next_line().await? else {
        anyhow::bail!("Connection closed by daemon before sending a response");
    };
    let msg: IpcMessage = serde_json::from_str(&line)?;
    Ok(msg)
}

#[cfg(not(windows))]
pub async fn ping_named_pipe(_pipe_name: &str) -> Result<IpcMessage> {
    anyhow::bail!("Named Pipe client is only available on Windows")
}

/// Full lifecycle of a single client connection (Named Pipe or STDIO):
/// reads NDJSON requests, dispatches them in parallel, and streams both responses and `JobEvent`s.
async fn handle_connection<R, W>(reader: R, writer: W, state: Arc<IpcServerState>)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<IpcMessage>();

    let writer_task = tokio::spawn(async move {
        let mut buf_writer = BufWriter::with_capacity(16 * 1024, writer);
        while let Some(first) = out_rx.recv().await {
            let mut write_failed = false;
            let mut next = Some(first);
            while let Some(msg) = next {
                match serde_json::to_string(&msg) {
                    Ok(line) => {
                        if buf_writer.write_all(line.as_bytes()).await.is_err()
                            || buf_writer.write_all(b"\n").await.is_err()
                        {
                            write_failed = true;
                            break;
                        }
                    }
                    Err(e) => {
                        warn!("Failed to serialize IpcMessage: {e}");
                    }
                }
                next = out_rx.try_recv().ok();
            }
            if write_failed || buf_writer.flush().await.is_err() {
                break;
            }
        }
    });

    let mut bcast_rx = state.job_manager.subscribe();
    let ev_out_tx = out_tx.clone();
    let event_task = tokio::spawn(async move {
        loop {
            match bcast_rx.recv().await {
                Ok(ev) => {
                    if ev_out_tx.send(IpcMessage::Event { event: ev }).is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    debug!("IPC client lagged: skipped {skipped} broadcast events");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<IpcRequest>(trimmed) {
            Ok(req) => {
                let st = Arc::clone(&state);
                let tx = out_tx.clone();
                tokio::spawn(async move {
                    let resp = dispatch_request(req, &st, &tx).await;
                    let _ = tx.send(resp);
                });
            }
            Err(e) => {
                let _ = out_tx.send(IpcMessage::Error {
                    id: "parse_error".into(),
                    code: -32700,
                    message: format!("Invalid request JSON: {e}"),
                    details: None,
                });
            }
        }
    }

    drop(out_tx);
    event_task.abort();
    let _ = writer_task.await;
}

async fn get_or_probe_hardware(
    state: &IpcServerState,
    paths: &HashMap<ToolKind, PathBuf>,
    force_refresh: bool,
) -> HardwareCapabilities {
    if !force_refresh {
        if let Some(cached) = state.hardware_cache.read().await.clone() {
            return cached;
        }
    }

    let _probe_guard = state.hardware_probe_lock.lock().await;
    if !force_refresh {
        if let Some(cached) = state.hardware_cache.read().await.clone() {
            return cached;
        }
    }

    let hw = HardwareProber::new(paths.clone())
        .probe_cached(force_refresh)
        .await;
    *state.hardware_cache.write().await = Some(hw.clone());
    hw
}

fn make_progress_cb(
    request_id: &str,
    operation: &str,
    out_tx: &mpsc::UnboundedSender<IpcMessage>,
) -> HdrProgressCallback {
    let req_id = request_id.to_string();
    let op = operation.to_string();
    let tx = out_tx.clone();
    Arc::new(move |u| {
        let _ = tx.send(IpcMessage::AnalysisProgress {
            progress: AnalysisProgressEvent {
                request_id: req_id.clone(),
                operation: op.clone(),
                stage: u.stage,
                message: u.message,
                percent: u.percent,
                throughput_mb_s: u.throughput_mb_s,
                eta_seconds: u.eta_seconds,
            },
        });
    })
}

async fn dispatch_request(
    req: IpcRequest,
    state: &IpcServerState,
    out_tx: &mpsc::UnboundedSender<IpcMessage>,
) -> IpcMessage {
    let id = req.id;

    match req.method {
        IpcMethod::Ping => IpcMessage::Response {
            id,
            result: IpcResult::Pong {
                protocol_version: PROTOCOL_VERSION.to_string(),
                daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                pipe_name: state.pipe_name.clone(),
            },
        },

        IpcMethod::GetToolchain => {
            let manager = ToolchainManager::new(state.tc_config.clone());
            let status = manager.inspect().await;
            let resolved = manager.resolve_paths();
            *state.tool_paths.write().await = resolved;
            IpcMessage::Response {
                id,
                result: IpcResult::Toolchain(status),
            }
        }

        IpcMethod::GetHardware => {
            let paths = state.tool_paths.read().await.clone();
            let hw = get_or_probe_hardware(state, &paths, false).await;
            IpcMessage::Response {
                id,
                result: IpcResult::Hardware(hw),
            }
        }

        IpcMethod::RefreshHardware => {
            let paths = state.tool_paths.read().await.clone();
            let hw = get_or_probe_hardware(state, &paths, true).await;
            IpcMessage::Response {
                id,
                result: IpcResult::Hardware(hw),
            }
        }

        IpcMethod::Probe { path } => {
            let paths = state.tool_paths.read().await.clone();
            let inspector = MediaInspector::new(paths);
            match inspector.inspect_cached(&path, &state.graph_cache).await {
                Ok(graph) => IpcMessage::Response {
                    id,
                    result: IpcResult::MediaGraph(graph),
                },
                Err(e) => err_msg(id, -32001, e.to_string(), None),
            }
        }

        IpcMethod::CropDetect {
            path,
            prefer_cuda,
            prefer_hwaccel,
        } => {
            let paths = state.tool_paths.read().await.clone();
            let Some(ffmpeg_bin) = paths.get(&ToolKind::Ffmpeg).cloned() else {
                return err_msg(id, -32002, "ffmpeg.exe not found in toolchain", None);
            };
            let inspector = MediaInspector::new(paths.clone());
            let graph = match inspector.inspect_cached(&path, &state.graph_cache).await {
                Ok(g) => g,
                Err(e) => return err_msg(id, -32001, e.to_string(), None),
            };
            let Some((w, h, bit_depth, codec_str)) = graph.tracks.iter().find_map(|t| match &t.details {
                TrackDetails::Video(v) if v.width > 0 && v.height > 0 => {
                    Some((v.width, v.height, v.bit_depth, format!("{} {}", t.codec_id, t.codec_name)))
                }
                _ => None,
            }) else {
                return err_msg(id, -32003, "No valid video track found in file", None);
            };

            let hwaccel = if prefer_hwaccel == Some(false) || prefer_cuda == Some(false) {
                None
            } else if prefer_cuda == Some(true) {
                Some("cuda")
            } else {
                let hw = get_or_probe_hardware(state, &paths, false).await;
                hw.preferred_crop_hwaccel_for(Some(&codec_str), bit_depth)
            };

            match crop::detect_crop_for_stream(
                &ffmpeg_bin,
                &path,
                w,
                h,
                bit_depth,
                graph.duration_ms,
                hwaccel,
            )
            .await
            {
                Ok(res) => IpcMessage::Response {
                    id,
                    result: IpcResult::AutoCrop(res),
                },
                Err(e) => err_msg(id, -32004, e.to_string(), None),
            }
        }

        IpcMethod::InspectDvFel {
            path,
            deep_scan,
            pixel_verify,
        } => {
            let manager = ToolchainManager::new(state.tc_config.clone());
            let cb = make_progress_cb(&id, "inspect_dv_fel", out_tx);
            match inspect_dv_fel_with_progress_cached(
                &path,
                deep_scan,
                pixel_verify,
                &manager,
                Some(state.graph_cache.as_ref()),
                Some(cb),
            )
            .await
            {
                Ok(res) => IpcMessage::Response {
                    id,
                    result: IpcResult::DvFelAnalysis(res),
                },
                Err(e) => err_msg(id, -32014, e.to_string(), None),
            }
        }

        IpcMethod::InspectDynamicHdrStats { path, max_points } => {
            let manager = ToolchainManager::new(state.tc_config.clone());
            let cb = make_progress_cb(&id, "inspect_dynamic_hdr_stats", out_tx);
            let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
            state
                .active_analyses
                .lock()
                .await
                .insert(id.clone(), cancel_tx);
            let res = inspect_dynamic_hdr_stats_with_progress_cached_cancellable(
                &path,
                max_points,
                &manager,
                Some(state.graph_cache.as_ref()),
                Some(cb),
                Some(cancel_rx),
            )
            .await;
            state.active_analyses.lock().await.remove(&id);
            match res {
                Ok(res) => IpcMessage::Response {
                    id,
                    result: IpcResult::DynamicHdrStats(res),
                },
                Err(HdrAnalysisError::Cancelled) => {
                    err_msg(id, -32099, "Analysis cancelled by user", None)
                }
                Err(e) => err_msg(id, -32015, e.to_string(), None),
            }
        }

        IpcMethod::CancelAnalysis { request_id } => {
            let active = state.active_analyses.lock().await;
            let cancelled = if let Some(req_id) = request_id {
                if let Some(tx) = active.get(&req_id) {
                    let _ = tx.send(true);
                    true
                } else {
                    false
                }
            } else {
                let any = !active.is_empty();
                for tx in active.values() {
                    let _ = tx.send(true);
                }
                any
            };
            IpcMessage::Response {
                id,
                result: IpcResult::AnalysisCancelled { cancelled },
            }
        }

        IpcMethod::EditRpuMetadata { spec } => {
            let manager = ToolchainManager::new(state.tc_config.clone());
            let cb = make_progress_cb(&id, "edit_rpu_metadata", out_tx);
            match edit_rpu_metadata_with_progress_cached(
                &spec,
                &manager,
                Some(state.graph_cache.as_ref()),
                Some(cb),
            )
            .await
            {
                Ok(res) => IpcMessage::Response {
                    id,
                    result: IpcResult::RpuEdited(res),
                },
                Err(e) => err_msg(id, -32016, e.to_string(), None),
            }
        }

        IpcMethod::ExportDynamicHdrPlot {
            input_path,
            output_path,
            plot_kind,
            target_nits,
        } => {
            let manager = ToolchainManager::new(state.tc_config.clone());
            let cb = make_progress_cb(&id, "export_dynamic_hdr_plot", out_tx);
            match export_dynamic_hdr_plot_with_progress_cached(
                &input_path,
                &output_path,
                plot_kind,
                target_nits,
                &manager,
                Some(state.graph_cache.as_ref()),
                Some(cb),
            )
            .await
            {
                Ok(res) => IpcMessage::Response {
                    id,
                    result: IpcResult::DynamicHdrPlotExported(res),
                },
                Err(e) => err_msg(id, -32017, e.to_string(), None),
            }
        }

        IpcMethod::ListPresets => IpcMessage::Response {
            id,
            result: IpcResult::Presets(RuleEngine::list_all_presets(&state.preset_store)),
        },

        IpcMethod::GetCustomPreset { preset_id } => IpcMessage::Response {
            id,
            result: IpcResult::CustomPreset(state.preset_store.get(&preset_id)),
        },

        IpcMethod::SaveCustomPreset { preset } => match state.preset_store.save(&preset) {
            Ok(info) => IpcMessage::Response {
                id,
                result: IpcResult::CustomPresetSaved(info),
            },
            Err(e) => err_msg(id, -32010, e.to_string(), None),
        },

        IpcMethod::DeleteCustomPreset { preset_id } => match state.preset_store.delete(&preset_id) {
            Ok(deleted) => IpcMessage::Response {
                id,
                result: IpcResult::CustomPresetDeleted { preset_id, deleted },
            },
            Err(e) => err_msg(id, -32011, e.to_string(), None),
        },

        IpcMethod::ApplyPreset {
            preset_id,
            inputs,
            output_path,
            preferred_languages,
            scratch_dir,
            cleanup_policy,
        } => {
            let paths = state.tool_paths.read().await.clone();
            let inspector = MediaInspector::new(paths.clone());
            let graphs = match inspector
                .inspect_many(&inputs, Some(&state.graph_cache), 4)
                .await
            {
                Ok(g) => g,
                Err(e) => return err_msg(id, -32001, e.to_string(), None),
            };
            let (preferred_gpu_backend, hardware_opt) =
                if RuleEngine::find_preset_info(&preset_id, &state.preset_store)
                    .is_some_and(|p| p.requires_gpu)
                {
                    let hw = get_or_probe_hardware(state, &paths, false).await;
                    (hw.preferred_encoder_backend(), Some(hw))
                } else {
                    (None, None)
                };
            let opts = PresetApplyOptions {
                output_path,
                preferred_languages: preferred_languages
                    .unwrap_or_else(|| vec!["eng".into()]),
                scratch_dir,
                cleanup_policy,
                preferred_gpu_backend,
                hardware: hardware_opt,
            };
            match RuleEngine::apply_preset_with_store(
                &preset_id,
                &graphs,
                &opts,
                &state.preset_store,
            ) {
                Ok(mut applied) => {
                    let active = state.job_manager.active_output_paths().await;
                    resolve_unique_job_output(&mut applied.job_spec.output, &active);
                    IpcMessage::Response {
                        id,
                        result: IpcResult::PresetApplied(applied),
                    }
                }
                Err(e) => err_msg(id, -32005, e.to_string(), None),
            }
        }

        IpcMethod::ScanBatch {
            input_dir,
            output_dir,
            preset_id,
            recursive,
            extensions,
        } => {
            let active = state.job_manager.active_output_paths().await;
            match BatchScanner::scan_with_reserved(
                &input_dir,
                &output_dir,
                &preset_id,
                recursive,
                extensions.as_deref(),
                &state.preset_store,
                &active,
            ) {
                Ok(scan) => IpcMessage::Response {
                    id,
                    result: IpcResult::BatchScanned(scan),
                },
                Err(e) => err_msg(id, -32012, e.to_string(), None),
            }
        }

        IpcMethod::SubmitBatch {
            input_dir,
            output_dir,
            preset_id,
            recursive,
            extensions,
            preferred_languages,
            scratch_dir,
            cleanup_policy,
            max_parallel_cpu,
            max_parallel_gpu,
            enable_streaming_pipe,
            auto_name_tracks,
            normalize_bcp47,
        } => match state
            .job_manager
            .submit_batch(
                &input_dir,
                &output_dir,
                &preset_id,
                recursive,
                extensions.as_deref(),
                preferred_languages.unwrap_or_else(|| vec!["eng".into()]),
                scratch_dir,
                cleanup_policy,
                max_parallel_cpu,
                max_parallel_gpu,
                enable_streaming_pipe,
                auto_name_tracks,
                normalize_bcp47,
                &state.preset_store,
            )
            .await
        {
            Ok(batch_res) => IpcMessage::Response {
                id,
                result: IpcResult::BatchSubmitted(batch_res),
            },
            Err(e) => err_msg(id, -32013, e.to_string(), None),
        },

        IpcMethod::PatchMkvHeaders { spec } => {
            let paths = state.tool_paths.read().await.clone();
            match nexusmuxer_core::mkv_patcher::patch_mkv_headers(&spec, &paths, &state.graph_cache)
                .await
            {
                Ok(res) => IpcMessage::Response {
                    id,
                    result: IpcResult::MkvHeadersPatched(res),
                },
                Err(e) => err_msg(id, -32018, e.to_string(), None),
            }
        }

        IpcMethod::RevertMkvHeaderPatch { snapshot_id } => {
            let paths = state.tool_paths.read().await.clone();
            match nexusmuxer_core::mkv_patcher::revert_mkv_header_patch(
                &snapshot_id,
                &paths,
                &state.graph_cache,
            )
            .await
            {
                Ok(res) => IpcMessage::Response {
                    id,
                    result: IpcResult::MkvHeadersPatched(res),
                },
                Err(e) => err_msg(id, -32019, e.to_string(), None),
            }
        }

        IpcMethod::ValidateJob {
            spec,
            enable_streaming_pipe,
        } => {
            let paths = state.tool_paths.read().await.clone();
            let hw = get_or_probe_hardware(state, &paths, false).await;
            let runner = JobRunner::new(paths)
                .with_scratch_root(state.scratch_root.clone())
                .with_streaming_pipe(enable_streaming_pipe.unwrap_or(true))
                .with_graph_cache(Arc::clone(&state.graph_cache))
                .with_cached_hardware(Some(hw));
            match runner.inspect_and_validate(&spec).await {
                Ok(ctx) => IpcMessage::Response {
                    id,
                    result: IpcResult::Validation(ctx.validation),
                },
                Err(e) => err_msg(id, -32006, e.to_string(), None),
            }
        }

        IpcMethod::PlanJob {
            mut spec,
            run_auto_crop,
            enable_streaming_pipe,
        } => {
            let paths = state.tool_paths.read().await.clone();
            let hw = get_or_probe_hardware(state, &paths, false).await;
            let runner = JobRunner::new(paths)
                .with_scratch_root(state.scratch_root.clone())
                .with_streaming_pipe(enable_streaming_pipe.unwrap_or(true))
                .with_graph_cache(Arc::clone(&state.graph_cache))
                .with_cached_hardware(Some(hw));
            let ctx = match runner.inspect_and_validate(&spec).await {
                Ok(c) => c,
                Err(e) => return err_msg(id, -32006, e.to_string(), None),
            };
            if !ctx.validation.is_valid {
                let details = serde_json::to_value(&ctx.validation).ok();
                return err_msg(id, -32007, "Pre-flight validation failed", details);
            }
            let active = state.job_manager.active_output_paths().await;
            resolve_unique_job_output(&mut spec.output, &active);
            match runner.build_plan(&spec, &ctx, run_auto_crop).await {
                Ok(planned) => IpcMessage::Response {
                    id,
                    result: IpcResult::Plan(planned.dag.to_protocol_plan()),
                },
                Err(e) => err_msg(id, -32008, e.to_string(), None),
            }
        }

        IpcMethod::SubmitJob {
            spec,
            max_parallel_cpu,
            max_parallel_gpu,
            enable_streaming_pipe,
            start_immediately,
        } => match state
            .job_manager
            .submit_job(
                spec,
                max_parallel_cpu,
                max_parallel_gpu,
                enable_streaming_pipe,
                start_immediately,
            )
            .await
        {
            Ok(summary) => IpcMessage::Response {
                id,
                result: IpcResult::JobSubmitted(summary),
            },
            Err(SubmitJobError::ValidationFailed(report)) => {
                let details = serde_json::to_value(&report).ok();
                err_msg(id, -32007, "Pre-flight validation failed", details)
            }
            Err(SubmitJobError::Run(e)) => err_msg(id, -32009, e.to_string(), None),
        },

        IpcMethod::ForceStartJob { job_id } => {
            let started = state.job_manager.force_start_job(&job_id).await;
            IpcMessage::Response {
                id,
                result: IpcResult::JobForceStarted { job_id, started },
            }
        }

        IpcMethod::CancelJob { job_id } => {
            let cancelled = state.job_manager.cancel_job(&job_id).await;
            IpcMessage::Response {
                id,
                result: IpcResult::JobCancelled { job_id, cancelled },
            }
        }

        IpcMethod::GetJobStatus { job_id } => {
            let status = state.job_manager.get_status(&job_id).await;
            IpcMessage::Response {
                id,
                result: IpcResult::JobStatus(status),
            }
        }

        IpcMethod::ListJobs => {
            let list = state.job_manager.list_jobs().await;
            IpcMessage::Response {
                id,
                result: IpcResult::JobsList(list),
            }
        }

        IpcMethod::ClearFinishedJobs => {
            let removed_count = state.job_manager.clear_finished_jobs().await;
            IpcMessage::Response {
                id,
                result: IpcResult::JobsCleared { removed_count },
            }
        }

        IpcMethod::ResolveOutputPath { path, is_directory } => {
            let active = state.job_manager.active_output_paths().await;
            let resolved_path = if is_directory {
                resolve_unique_dir_path(&path, &active)
            } else {
                resolve_unique_file_path(&path, &active)
            };
            let renamed = resolved_path != path;
            IpcMessage::Response {
                id,
                result: IpcResult::OutputPathResolved {
                    original_path: path,
                    resolved_path,
                    renamed,
                },
            }
        }
    }
}

fn err_msg(
    id: String,
    code: i32,
    message: impl Into<String>,
    details: Option<serde_json::Value>,
) -> IpcMessage {
    IpcMessage::Error {
        id,
        code,
        message: message.into(),
        details,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use tokio::net::windows::named_pipe::ClientOptions;

    #[tokio::test]
    async fn secured_named_pipe_accepts_current_user_client() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pipe_name = format!(
            r"\\.\pipe\nexusmuxer-acl-test-{}-{nanos}",
            std::process::id(),
        );
        let sec = CurrentUserPipeSecurity::new().unwrap();
        let server = create_secured_pipe(&pipe_name, true, &sec).unwrap();

        let srv_task = tokio::spawn(async move {
            server.connect().await.unwrap();
            let (r, mut w) = tokio::io::split(server);
            let mut line = String::new();
            let mut br = BufReader::new(r);
            br.read_line(&mut line).await.unwrap();
            w.write_all(b"pong\n").await.unwrap();
            w.flush().await.unwrap();
            line
        });

        let client = ClientOptions::new().open(&pipe_name).unwrap();
        let (r, mut w) = tokio::io::split(client);
        w.write_all(b"ping\n").await.unwrap();
        w.flush().await.unwrap();
        let mut resp = String::new();
        BufReader::new(r).read_line(&mut resp).await.unwrap();

        assert_eq!(srv_task.await.unwrap().trim(), "ping");
        assert_eq!(resp.trim(), "pong");
    }
}
