pub mod ipc_server;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use ipc_server::{ping_named_pipe, serve_named_pipe, serve_stdio, IpcServerState};
use nexusmuxer_adapters::crop;
use nexusmuxer_core::batch::BatchScanner;
use nexusmuxer_core::dag::{DagExecutionPlan, DagExecutor, ExecutableNode};
use nexusmuxer_core::hardware::HardwareProber;
use nexusmuxer_core::hdr_analysis::{
    edit_rpu_metadata, export_dynamic_hdr_plot, inspect_dv_fel, inspect_dynamic_hdr_stats,
};
use nexusmuxer_core::inspector::MediaInspector;
use nexusmuxer_core::presets::{CustomPresetStore, PresetApplyOptions, RuleEngine};
use nexusmuxer_core::runner::{recommended_cpu_parallelism, JobRunError, JobRunner, PostMuxVerification};
use nexusmuxer_core::scratch::ScratchManager;
use nexusmuxer_core::toolchain::{ToolchainConfig, ToolchainManager};
use nexusmuxer_protocol::{
    AnalysisProgressEvent, AutoCropResult, BatchScanResult, BatchSubmitResult, CleanupPolicy,
    CustomPresetSpec, DagPlan, DvFelAnalysis, DynamicHdrPlotExportResult, DynamicHdrPlotKind,
    DynamicHdrStats, HardwareCapabilities, IpcMessage, IpcRequest, IssueSeverity, JobEvent,
    JobOutputMode, JobSpec, JobSummary, JobTerminalStatus, L6MetadataOverride, LogLevel,
    MediaGraph, NodeResource, PresetApplyResult, PresetInfo, RpuEditResult, RpuStudioEditSpec,
    ToolKind, ToolchainStatus, TrackAction, TrackDetails, TrackKind, TrackOperation,
    ValidationReport, IPC_NAMED_PIPE, PROTOCOL_VERSION,
};
use nexusmuxer_win32::{free_disk_space_bytes, ProcessPriority};
use schemars::schema_for;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

#[derive(Parser)]
#[command(
    name = "NexusMuxer (NexMux)",
    version,
    about = "Advanced Windows x64 video muxing engine"
)]
struct Cli {
    /// Custom portable tools directory (optional).
    #[arg(long, global = true)]
    tools_dir: Option<PathBuf>,

    /// Do not search for external binaries in the Windows system PATH.
    #[arg(long, global = true)]
    no_system_path: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Checks detected external binaries and NVIDIA/CUDA GPU status.
    Doctor {
        /// Print ToolchainStatus output as JSON (GUI-ready).
        #[arg(long)]
        json: bool,
    },
    /// Inspects GPUs, driver, CUDA/QSV/AMF, and supported hardware encode/decode codecs.
    Hardware {
        /// Force a live re-probe, bypassing the persistent hardware cache.
        #[arg(long)]
        refresh: bool,
        /// Print HardwareCapabilities as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspects a video/audio/subtitle/RPU file and builds the unified MediaGraph.
    Probe {
        /// Path to the file to inspect (.mkv, .mp4, .ts, .hevc, .ac3, .srt, RPU.bin, etc.).
        file: PathBuf,
        /// Print the complete MediaGraph as JSON (identical contract to the GUI).
        #[arg(long)]
        json: bool,
    },
    /// Automatically detects black bars (for DV RPU L5 and GPU crop) using hardware decoding.
    CropDetect {
        /// Video file to sample.
        file: PathBuf,
        /// Force software CPU decoding, bypassing GPU hardware acceleration.
        #[arg(long, alias = "no-hwaccel")]
        no_cuda: bool,
        /// Print AutoCropResult as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspects a Dolby Vision Profile 7 stream for complex FEL data requiring baking (VID-01).
    InspectFel {
        /// Input container (.mkv/.mp4/.ts), raw .hevc, or RPU .bin file.
        file: PathBuf,
        /// Scan every frame of the RPU instead of 10 sampled windows.
        #[arg(long)]
        deep: bool,
        /// Run optional VapourSynth + felbaker pixel verification on the peak sample.
        #[arg(long)]
        pixel_verify: bool,
        /// Print DvFelAnalysis as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Analyzes Dolby Vision RPU (L1/L2/L8/L5/L6/L9/L11 + Fake DV check) and/or HDR10+ metadata (VID-02).
    HdrStats {
        /// Input container (.mkv/.mp4/.ts), raw .hevc, RPU .bin, or HDR10+ .json file.
        file: PathBuf,
        /// Maximum number of downsampled plot points (default: 360).
        #[arg(long)]
        max_points: Option<usize>,
        /// Print DynamicHdrStats as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Edits Dolby Vision RPU metadata via dovi_tool editor with atomic commit (VID-02).
    EditRpu {
        /// Input RPU .bin file.
        input: PathBuf,
        /// Output RPU .bin file (committed atomically via .part.bin).
        #[arg(long)]
        out: PathBuf,
        /// Optional conversion mode (0 = keep, 2 = P8.1, 3 = P5->8.1).
        #[arg(long)]
        mode: Option<u8>,
        /// Remove CMv4.0 metadata blocks.
        #[arg(long)]
        remove_cmv4: bool,
        /// Remove polynomial/MMR reshaping curves.
        #[arg(long)]
        remove_mapping: bool,
        /// Zero out L5 active area borders.
        #[arg(long)]
        crop_l5: bool,
        /// Drop L5 active area block.
        #[arg(long)]
        drop_l5: bool,
        /// Set L6 static metadata (format: max_dml,min_dml,max_cll,max_fall).
        #[arg(long)]
        l6: Option<String>,
        /// Set L9 mastering display primaries (e.g. DCIP3D65, BT2020).
        #[arg(long)]
        l9: Option<String>,
        /// Set L11 content_type integer.
        #[arg(long)]
        l11: Option<u8>,
        /// Print RpuEditResult as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Exports a high-resolution PNG chart for Dolby Vision L1/L2/L8 or HDR10+ metadata (VID-02).
    ExportHdrPlot {
        /// Input container, raw .hevc, RPU .bin, or HDR10+ .json file.
        input: PathBuf,
        /// Output PNG file path.
        #[arg(long)]
        out: PathBuf,
        /// Plot kind: dovi_l1, dovi_l2, dovi_l8, or hdr10_plus.
        #[arg(long, default_value = "dovi_l1")]
        kind: String,
        /// Optional target display nits for L2/L8 plots (e.g. 100, 600, 1000).
        #[arg(long)]
        target_nits: Option<u32>,
        /// Print DynamicHdrPlotExportResult as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Lists all available Smart Presets (built-in + user-saved custom presets).
    Presets {
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Saves or updates a custom Smart Preset from a JSON file into `%AppData%\NexusMuxer\presets`.
    PresetSave {
        /// JSON file containing a `CustomPresetSpec`.
        preset_file: PathBuf,
    },
    /// Deletes a user-saved custom Smart Preset.
    PresetDelete {
        /// ID of the custom preset to delete.
        preset_id: String,
    },
    /// Applies a Smart Preset (built-in or custom) to one or more files.
    ApplyPreset {
        /// Smart Preset ID (use `nexmux presets` for the full list).
        preset_id: String,
        /// One or more source files.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// Output file (or destination folder for Audio-Only / Demux presets).
        #[arg(long)]
        out: PathBuf,
        /// Comma-separated preferred languages in priority order (default: eng).
        #[arg(long, default_value = "eng")]
        lang: String,
        /// Custom scratch directory (optional).
        #[arg(long)]
        scratch_dir: Option<PathBuf>,
        /// Save the generated JobSpec JSON to disk.
        #[arg(long)]
        save_job: Option<PathBuf>,
        /// Immediately execute the job generated by the preset.
        #[arg(long)]
        run: bool,
        /// Show validation and the DAG plan without spawning processes.
        #[arg(long)]
        dry_run: bool,
        /// Disable in-RAM streaming pipes and force classic Disk-Staged mode.
        #[arg(long)]
        no_pipe: bool,
        /// Print the full result (PresetApplyResult) as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Scans a folder (e.g. TV series season) and batch-processes all files with a Smart Preset.
    Batch {
        /// Input folder containing video files.
        input_dir: PathBuf,
        /// Output folder (preserves subfolder hierarchy).
        #[arg(long)]
        out_dir: PathBuf,
        /// Smart Preset ID to apply to each file.
        #[arg(long)]
        preset: String,
        /// Recursively scan subfolders as well.
        #[arg(long)]
        recursive: bool,
        /// Comma-separated file extensions to include (default: mkv,mp4,mov,ts,m2ts,webm).
        #[arg(long)]
        extensions: Option<String>,
        /// Comma-separated preferred languages (default: eng).
        #[arg(long, default_value = "eng")]
        lang: String,
        /// Custom scratch directory (optional).
        #[arg(long)]
        scratch_dir: Option<PathBuf>,
        /// Only preview discovered files without running any jobs.
        #[arg(long)]
        dry_run: bool,
        /// Disable in-RAM streaming pipes.
        #[arg(long)]
        no_pipe: bool,
        /// Parallel CPU/I/O node limit per job (default: 2).
        #[arg(long, default_value_t = recommended_cpu_parallelism())]
        max_parallel_cpu: usize,
        /// Parallel GPU node limit.
        #[arg(long)]
        max_parallel_gpu: Option<usize>,
        /// Print the scan as JSON (when combined with --dry-run).
        #[arg(long)]
        json: bool,
    },
    /// Starts the JSON-RPC IPC daemon for the GUI (Windows Named Pipe or --stdio).
    Serve {
        /// Windows Named Pipe name (default: \\.\pipe\nexusmuxer-ipc).
        #[arg(long, default_value = IPC_NAMED_PIPE)]
        pipe: String,
        /// Use NDJSON over stdin/stdout instead of a Named Pipe (ideal for embedding or testing).
        #[arg(long)]
        stdio: bool,
        /// Default scratch directory for jobs received over IPC.
        #[arg(long)]
        scratch_dir: Option<PathBuf>,
        /// Parallel CPU/I/O node limit per job (default: 2).
        #[arg(long, default_value_t = recommended_cpu_parallelism())]
        max_parallel_cpu: usize,
        /// Parallel GPU node limit (defaults to HardwareProber recommendation if omitted).
        #[arg(long)]
        max_parallel_gpu: Option<usize>,
        /// Maximum number of jobs running concurrently in the global queue (default: 1).
        #[arg(long, default_value_t = 1)]
        max_concurrent_jobs: usize,
        /// PID of the owning GUI process: once it exits (including via crash) and the daemon
        /// has no queued/running jobs or connected clients, the daemon shuts down automatically.
        #[arg(long)]
        parent_pid: Option<u32>,
    },
    /// Sends a health-check `ping` to the IPC daemon listening on the Named Pipe.
    IpcPing {
        /// Windows Named Pipe name to query.
        #[arg(long, default_value = IPC_NAMED_PIPE)]
        pipe: String,
    },
    /// Runs pre-flight validation on a JobSpec JSON file.
    Validate {
        /// JSON file containing the JobSpec.
        job_file: PathBuf,
        /// Disable optimized streaming-pipe space calculation.
        #[arg(long)]
        no_pipe: bool,
        /// Print ValidationReport as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Plans the DAG from a JobSpec JSON (pure dry-run without writing files to disk).
    Plan {
        /// JSON file containing the JobSpec.
        job_file: PathBuf,
        /// Also run NVDEC CUDA auto-crop detection during planning.
        #[arg(long)]
        auto_crop: bool,
        /// Disable in-RAM streaming pipes and use classic Disk-Staged mode.
        #[arg(long)]
        no_pipe: bool,
        /// Print DagPlan as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Validates, plans, and executes a complete job from a JobSpec JSON file.
    Run {
        /// JSON file containing the JobSpec.
        job_file: PathBuf,
        /// Show the DAG plan without spawning any processes.
        #[arg(long)]
        dry_run: bool,
        /// Disable in-RAM streaming pipes and use classic Disk-Staged mode.
        #[arg(long)]
        no_pipe: bool,
        /// Parallel CPU/I/O node limit (default: 2).
        #[arg(long, default_value_t = recommended_cpu_parallelism())]
        max_parallel_cpu: usize,
        /// Parallel GPU node limit (defaults to HardwareProber recommendation if omitted).
        #[arg(long)]
        max_parallel_gpu: Option<usize>,
    },
    /// CLI shortcut for pure Demux mode: extracts all tracks (and optionally RPU/HDR10+/chapters).
    QuickDemux {
        /// Source container file (.mkv, .mp4, .ts, .m2ts).
        input: PathBuf,
        /// Destination folder for the extracted components.
        #[arg(long)]
        out_dir: PathBuf,
        /// Optional filename prefix for extracted files.
        #[arg(long)]
        prefix: Option<String>,
        /// Also extract the Dolby Vision RPU file (.bin).
        #[arg(long)]
        rpu: bool,
        /// Also extract HDR10+ dynamic metadata (.json).
        #[arg(long)]
        hdr10plus: bool,
        /// Also extract XML chapters (on Matroska sources).
        #[arg(long)]
        chapters: bool,
        /// Show the DAG plan without executing.
        #[arg(long)]
        dry_run: bool,
        /// Keep the scratch folder after completion.
        #[arg(long)]
        keep_scratch: bool,
    },
    /// Updates the external toolchain in `tools\` by running `scripts\fetch-tools.ps1`.
    UpdateTools {
        /// Custom path to the `fetch-tools.ps1` script (optional).
        #[arg(long)]
        script: Option<PathBuf>,
        /// Force re-downloading tools that are already present.
        #[arg(long)]
        force: bool,
    },
    /// Runs an end-to-end Disk-Staged DAG test (Win32 Job Objects, progress, atomic .part, cache).
    DagTest {
        /// Source file to remux (.mkv / .mp4 / .ts).
        input: PathBuf,
        /// Final output MKV file.
        output: PathBuf,
        /// Scratch directory (default: system temporary folder).
        #[arg(long)]
        scratch_dir: Option<PathBuf>,
        /// Custom job ID (reuse the same ID with --keep-scratch to test resume/cache).
        #[arg(long)]
        job_id: Option<String>,
        /// Add a second parallel branch (audio extraction to AC3 with FFmpeg).
        #[arg(long)]
        parallel_audio: bool,
        /// Keep the scratch folder on completion to inspect manifest.json or test resume.
        #[arg(long)]
        keep_scratch: bool,
        /// Print the DAG plan (DagPlan JSON) without spawning any processes.
        #[arg(long)]
        dry_run: bool,
        /// Parallel CPU/I/O node limit (default: 2).
        #[arg(long, default_value_t = recommended_cpu_parallelism())]
        max_parallel_cpu: usize,
        /// Parallel GPU node limit (defaults to HardwareProber recommendation if omitted).
        #[arg(long)]
        max_parallel_gpu: Option<usize>,
    },
    /// Exports all 20 IPC protocol JSON schemas for the GUI project.
    ExportSchema {
        /// Destination folder for the JSON schemas.
        #[arg(long, default_value = "schemas")]
        out: PathBuf,
    },
}

pub async fn run() -> Result<()> {
    // Always write diagnostic logs to stderr so stdout stays 100% clean for --json and --stdio IPC.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "nexusmuxer=info".into()),
        )
        .init();

    let cli = Cli::parse();

    let mut tc_config = ToolchainConfig::default();
    if let Some(dir) = cli.tools_dir {
        tc_config.portable_tools_dir = Some(dir);
    }
    tc_config.allow_system_path = !cli.no_system_path;

    let preset_store = CustomPresetStore::default();

    match cli.command {
        Commands::Doctor { json } => {
            let manager = ToolchainManager::new(tc_config);
            let status = manager.inspect().await;

            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_doctor_report(&status);
                let hw = HardwareProber::new(manager.resolve_paths()).probe().await;
                println!();
                print_hardware_report(&hw);
            }
        }
        Commands::Hardware { refresh, json } => {
            let manager = ToolchainManager::new(tc_config);
            let hw = HardwareProber::new(manager.resolve_paths())
                .probe_cached(refresh)
                .await;

            if json {
                println!("{}", serde_json::to_string_pretty(&hw)?);
            } else {
                print_hardware_report(&hw);
            }
        }
        Commands::Probe { file, json } => {
            let manager = ToolchainManager::new(tc_config);
            let inspector = MediaInspector::new(manager.resolve_paths());
            let graph = inspector.inspect(&file).await?;

            if json {
                println!("{}", serde_json::to_string_pretty(&graph)?);
            } else {
                print_media_graph(&graph);
            }
        }
        Commands::CropDetect {
            file,
            no_cuda,
            json,
        } => {
            let manager = ToolchainManager::new(tc_config);
            let paths = manager.resolve_paths();
            let Some(ffmpeg_bin) = paths.get(&ToolKind::Ffmpeg).cloned() else {
                bail!("ffmpeg.exe not found in toolchain");
            };

            let inspector = MediaInspector::new(paths.clone());
            let graph = inspector.inspect(&file).await?;

            let Some((width, height, bit_depth, codec_str)) = graph.tracks.iter().find_map(|t| match &t.details {
                TrackDetails::Video(v) if v.width > 0 && v.height > 0 => {
                    Some((v.width, v.height, v.bit_depth, format!("{} {}", t.codec_id, t.codec_name)))
                }
                _ => None,
            }) else {
                bail!("No valid video track found in file");
            };

            let hwaccel = if no_cuda {
                None
            } else {
                let hw = HardwareProber::new(paths).probe().await;
                hw.preferred_crop_hwaccel_for(Some(&codec_str), bit_depth)
            };

            let result = crop::detect_crop_for_stream(
                &ffmpeg_bin,
                &file,
                width,
                height,
                bit_depth,
                graph.duration_ms,
                hwaccel,
            )
            .await?;

            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                print_crop_report(&result);
            }
        }
        Commands::Presets { json } => {
            let presets = RuleEngine::list_all_presets(&preset_store);
            if json {
                println!("{}", serde_json::to_string_pretty(&presets)?);
            } else {
                print_presets_list(&presets);
            }
        }
        Commands::PresetSave { preset_file } => {
            let raw = std::fs::read_to_string(&preset_file)
                .with_context(|| format!("Failed to read {}", preset_file.display()))?;
            let spec: CustomPresetSpec = serde_json::from_str(&raw)
                .with_context(|| format!("Invalid CustomPresetSpec JSON in {}", preset_file.display()))?;
            let info = preset_store.save(&spec)?;
            println!(
                "Custom preset '{}' ({}) saved in {}",
                info.id,
                info.name,
                preset_store
                    .root_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "%AppData%\\NexusMuxer\\presets".into())
            );
        }
        Commands::PresetDelete { preset_id } => {
            let deleted = preset_store.delete(&preset_id)?;
            if deleted {
                println!("Custom preset '{preset_id}' deleted.");
            } else {
                println!("No custom preset found with ID '{preset_id}'.");
            }
        }
        Commands::ApplyPreset {
            preset_id,
            inputs,
            out,
            lang,
            scratch_dir,
            save_job,
            run: should_run,
            dry_run,
            no_pipe,
            json,
        } => {
            let manager = ToolchainManager::new(tc_config.clone());
            let resolved_paths = manager.resolve_paths();
            let (preferred_gpu_backend, hardware_opt) =
                if RuleEngine::find_preset_info(&preset_id, &preset_store)
                    .is_some_and(|p| p.requires_gpu)
                {
                    let hw = HardwareProber::new(resolved_paths.clone()).probe().await;
                    (hw.preferred_encoder_backend(), Some(hw))
                } else {
                    (None, None)
                };
            let inspector = MediaInspector::new(resolved_paths);
            let mut graphs = Vec::with_capacity(inputs.len());
            for input in &inputs {
                graphs.push(inspector.inspect(input).await?);
            }

            let preferred_languages: Vec<String> = lang
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();

            let applied = RuleEngine::apply_preset_with_store(
                &preset_id,
                &graphs,
                &PresetApplyOptions {
                    output_path: out,
                    preferred_languages,
                    scratch_dir,
                    cleanup_policy: None,
                    preferred_gpu_backend,
                    hardware: hardware_opt,
                },
                &preset_store,
            )?;

            if let Some(save_path) = &save_job {
                if let Some(parent) = save_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                std::fs::write(save_path, serde_json::to_string_pretty(&applied.job_spec)?)?;
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&applied)?);
            } else {
                print_preset_applied(&applied, save_job.as_deref());
            }

            if should_run || dry_run {
                println!();
                Box::pin(execute_job_spec(
                    tc_config,
                    applied.job_spec,
                    dry_run,
                    2,
                    None,
                    !no_pipe,
                ))
                .await?;
            }
        }
        Commands::Batch {
            input_dir,
            out_dir,
            preset,
            recursive,
            extensions,
            lang,
            scratch_dir,
            dry_run,
            no_pipe,
            max_parallel_cpu,
            max_parallel_gpu,
            json,
        } => {
            let ext_vec: Option<Vec<String>> = extensions.map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .map(ToString::to_string)
                    .collect()
            });

            let scan = BatchScanner::scan(
                &input_dir,
                &out_dir,
                &preset,
                recursive,
                ext_vec.as_deref(),
                &preset_store,
            )?;

            if dry_run {
                if json {
                    println!("{}", serde_json::to_string_pretty(&scan)?);
                } else {
                    print_batch_scan(&scan);
                }
                return Ok(());
            }

            print_batch_scan(&scan);
            if scan.items.is_empty() {
                println!("No matching files found in folder.");
                return Ok(());
            }

            let preferred_languages: Vec<String> = lang
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();

            let manager = ToolchainManager::new(tc_config.clone());
            let resolved_paths = manager.resolve_paths();
            let (preferred_gpu_backend, hardware_opt) =
                if RuleEngine::find_preset_info(&preset, &preset_store)
                    .is_some_and(|p| p.requires_gpu)
                {
                    let hw = HardwareProber::new(resolved_paths.clone()).probe().await;
                    (hw.preferred_encoder_backend(), Some(hw))
                } else {
                    (None, None)
                };
            let inspector = MediaInspector::new(resolved_paths);
            let total = scan.items.len();
            let mut succeeded = 0usize;
            let mut failed = 0usize;

            for (idx, item) in scan.items.into_iter().enumerate() {
                println!(
                    "\n================ [Batch {}/{}] {} ================",
                    idx + 1,
                    total,
                    item.relative_path.display()
                );
                let graph = match inspector.inspect(&item.input_path).await {
                    Ok(g) => g,
                    Err(e) => {
                        eprintln!("  [ERR] Probe failed: {e}");
                        failed += 1;
                        continue;
                    }
                };
                let applied = match RuleEngine::apply_preset_with_store(
                    &preset,
                    &[graph],
                    &PresetApplyOptions {
                        output_path: item.suggested_output_path,
                        preferred_languages: preferred_languages.clone(),
                        scratch_dir: scratch_dir.clone(),
                        cleanup_policy: None,
                        preferred_gpu_backend,
                        hardware: hardware_opt.clone(),
                    },
                    &preset_store,
                ) {
                    Ok(a) => a,
                    Err(e) => {
                        eprintln!("  [ERR] Preset failed: {e}");
                        failed += 1;
                        continue;
                    }
                };

                match Box::pin(execute_job_spec(
                    tc_config.clone(),
                    applied.job_spec,
                    false,
                    max_parallel_cpu,
                    max_parallel_gpu,
                    !no_pipe,
                ))
                .await
                {
                    Ok(()) => succeeded += 1,
                    Err(e) => {
                        eprintln!("  [ERR] Job failed: {e}");
                        failed += 1;
                    }
                }
            }

            println!(
                "\n=== Batch Summary: {succeeded}/{total} completed | {failed} errors ==="
            );
            if failed > 0 {
                bail!("Batch completed with {failed} errors");
            }
        }
        Commands::Serve {
            pipe,
            stdio,
            scratch_dir,
            max_parallel_cpu,
            max_parallel_gpu,
            max_concurrent_jobs,
            parent_pid,
        } => {
            let scratch_root = scratch_dir.unwrap_or_else(std::env::temp_dir);
            let state = Arc::new(IpcServerState::new(
                tc_config,
                scratch_root,
                pipe,
                max_parallel_cpu,
                max_parallel_gpu,
                max_concurrent_jobs,
            ));
            if stdio {
                serve_stdio(state).await?;
            } else {
                serve_named_pipe(state, parent_pid).await?;
            }
        }
        Commands::IpcPing { pipe } => {
            let msg = ping_named_pipe(&pipe).await?;
            println!("{}", serde_json::to_string_pretty(&msg)?);
        }
        Commands::Validate {
            job_file,
            no_pipe,
            json,
        } => {
            let spec = load_job_spec(&job_file)?;
            let manager = ToolchainManager::new(tc_config);
            let runner =
                JobRunner::new(manager.resolve_paths()).with_streaming_pipe(!no_pipe);
            let ctx = runner.inspect_and_validate(&spec).await?;

            if json {
                println!("{}", serde_json::to_string_pretty(&ctx.validation)?);
            } else {
                print_validation_report(&ctx.validation);
            }

            if !ctx.validation.is_valid {
                bail!("Pre-flight validation failed");
            }
        }
        Commands::Plan {
            job_file,
            auto_crop,
            no_pipe,
            json,
        } => {
            let spec = load_job_spec(&job_file)?;
            let manager = ToolchainManager::new(tc_config);
            let runner =
                JobRunner::new(manager.resolve_paths()).with_streaming_pipe(!no_pipe);
            let ctx = runner.inspect_and_validate(&spec).await?;

            if !ctx.validation.is_valid {
                print_validation_report(&ctx.validation);
                bail!("Cannot plan DAG: validation failed");
            }

            let planned = runner.build_plan(&spec, &ctx, auto_crop).await?;
            let proto = planned.dag.to_protocol_plan();

            if json {
                println!("{}", serde_json::to_string_pretty(&proto)?);
            } else {
                print_validation_report(&ctx.validation);
                println!();
                print_dag_plan(&proto, &planned.warnings);
            }
        }
        Commands::Run {
            job_file,
            dry_run,
            no_pipe,
            max_parallel_cpu,
            max_parallel_gpu,
        } => {
            let spec = load_job_spec(&job_file)?;
            Box::pin(execute_job_spec(
                tc_config,
                spec,
                dry_run,
                max_parallel_cpu,
                max_parallel_gpu,
                !no_pipe,
            ))
            .await?;
        }
        Commands::QuickDemux {
            input,
            out_dir,
            prefix,
            rpu,
            hdr10plus,
            chapters,
            dry_run,
            keep_scratch,
        } => {
            let manager = ToolchainManager::new(tc_config.clone());
            let inspector = MediaInspector::new(manager.resolve_paths());
            let graph = inspector.inspect(&input).await?;

            let track_ops: Vec<TrackOperation> = graph
                .tracks
                .iter()
                .map(|t| TrackOperation {
                    source_input_index: 0,
                    source_track_index: t.index,
                    action: TrackAction::Copy,
                    override_language: None,
                    override_title: None,
                    set_default: None,
                    set_forced: None,
                    set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
                    delay_ms_override: None,
                    frame_rate_override: None,
                    demux_filename_override: None,
                })
                .collect();

            let spec = JobSpec {
                job_id: ScratchManager::generate_job_id(),
                inputs: vec![input],
                output: JobOutputMode::Demux {
                    output_dir: out_dir,
                    filename_prefix: prefix,
                    extract_chapters: chapters,
                    extract_attachments: false,
                    extract_rpu: rpu,
                    extract_hdr10_plus: hdr10plus,
                    sidecars: Vec::new(),
                },
                scratch_dir: None,
                track_ops,
                cleanup_policy: if keep_scratch {
                    CleanupPolicy::KeepAllIntermediates
                } else {
                    CleanupPolicy::AlwaysDelete
                },
                verify_output: false,
            };

            Box::pin(execute_job_spec(tc_config, spec, dry_run, 2, None, true)).await?;
        }
        Commands::UpdateTools { script, force } => {
            run_update_tools(script, force).await?;
        }
        Commands::DagTest {
            input,
            output,
            scratch_dir,
            job_id,
            parallel_audio,
            keep_scratch,
            dry_run,
            max_parallel_cpu,
            max_parallel_gpu,
        } => {
            Box::pin(run_dag_test(
                tc_config,
                input,
                output,
                scratch_dir,
                job_id,
                parallel_audio,
                keep_scratch,
                dry_run,
                max_parallel_cpu,
                max_parallel_gpu,
            ))
            .await?;
        }
        Commands::ExportSchema { out } => {
            export_all_schemas(&out)?;
            println!(
                "Exported 21 protocol v{PROTOCOL_VERSION} schemas to: {}",
                out.display()
            );
        }
        Commands::InspectFel {
            file,
            deep,
            pixel_verify,
            json,
        } => {
            let manager = ToolchainManager::new(tc_config);
            let res = inspect_dv_fel(&file, deep, pixel_verify, &manager).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                print_dv_fel_analysis(&res);
            }
        }
        Commands::HdrStats {
            file,
            max_points,
            json,
        } => {
            let manager = ToolchainManager::new(tc_config);
            let res = inspect_dynamic_hdr_stats(&file, max_points, &manager).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                print_dynamic_hdr_stats(&res);
            }
        }
        Commands::EditRpu {
            input,
            out,
            mode,
            remove_cmv4,
            remove_mapping,
            crop_l5,
            drop_l5,
            l6,
            l9,
            l11,
            json,
        } => {
            let l6_override = if let Some(s) = l6 {
                let parts: Vec<u16> = s
                    .split(',')
                    .map(|p| p.trim().parse::<u16>())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .context("Invalid --l6 format; expected max_dml,min_dml,max_cll,max_fall")?;
                if parts.len() != 4 {
                    bail!("--l6 requires 4 comma-separated values: max_dml,min_dml,max_cll,max_fall");
                }
                Some(L6MetadataOverride {
                    max_display_mastering_luminance: parts[0],
                    min_display_mastering_luminance: parts[1],
                    max_content_light_level: parts[2],
                    max_frame_average_light_level: parts[3],
                })
            } else {
                None
            };
            let spec = RpuStudioEditSpec {
                input_path: input,
                output_path: out,
                mode,
                remove_cmv4,
                remove_mapping,
                crop_l5,
                drop_l5,
                source_rpu_for_levels: None,
                copy_rpu_levels: Vec::new(),
                allow_cmv4_transfer: false,
                add_cmv4_default_metadata: false,
                l6: l6_override,
                l9_primaries: l9,
                l11_content_type: l11,
            };
            let manager = ToolchainManager::new(tc_config);
            let res = edit_rpu_metadata(&spec, &manager).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                print_rpu_edit_result(&res);
            }
        }
        Commands::ExportHdrPlot {
            input,
            out,
            kind,
            target_nits,
            json,
        } => {
            let plot_kind = match kind.trim().to_ascii_lowercase().as_str() {
                "dovi_l1" | "l1" => DynamicHdrPlotKind::DoviL1,
                "dovi_l2" | "l2" => DynamicHdrPlotKind::DoviL2,
                "dovi_l8" | "l8" => DynamicHdrPlotKind::DoviL8,
                "hdr10_plus" | "hdr10+" | "hdr10plus" => DynamicHdrPlotKind::Hdr10Plus,
                other => bail!("Unsupported --kind '{other}'; expected dovi_l1, dovi_l2, dovi_l8, or hdr10_plus"),
            };
            let manager = ToolchainManager::new(tc_config);
            let res = export_dynamic_hdr_plot(&input, &out, plot_kind, target_nits, &manager).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!(
                    "Exported {:?} chart to {} ({} bytes)",
                    res.plot_kind,
                    res.output_path.display(),
                    res.file_size_bytes
                );
            }
        }
    }

    Ok(())
}

async fn run_update_tools(script_override: Option<PathBuf>, force: bool) -> Result<()> {
    let candidate = match script_override {
        Some(p) => std::fs::canonicalize(&p).ok().filter(|c| c.is_file()),
        None => {
            let exe = std::env::current_exe().ok().and_then(|e| std::fs::canonicalize(e).ok());
            exe.and_then(|e| {
                let exe_dir = e.parent()?;
                let candidates = [
                    exe_dir.join("scripts").join("fetch-tools.ps1"),
                    exe_dir.parent()?.join("scripts").join("fetch-tools.ps1"),
                    exe_dir
                        .parent()?
                        .parent()?
                        .join("scripts")
                        .join("fetch-tools.ps1"),
                ];
                candidates
                    .into_iter()
                    .find(|p| p.is_file())
                    .and_then(|p| std::fs::canonicalize(p).ok())
            })
        }
    };

    let Some(script_path) = candidate else {
        bail!(
            "Toolchain update script not found next to the executable. To update tools, download a newer NexusMuxer installer or specify an explicit script with `--script <path>`."
        );
    };

    let tools_dir = script_path
        .parent()
        .and_then(|p| p.parent())
        .map(|root| root.join("tools"));

    let ps_exe = std::env::var_os("SystemRoot")
        .map(|sr| {
            PathBuf::from(sr)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"));

    println!(
        "Starting toolchain update via: {}",
        script_path.display()
    );
    let mut cmd = tokio::process::Command::new(&ps_exe);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "RemoteSigned",
        "-File",
        &script_path.display().to_string(),
    ]);
    if let Some(dir) = tools_dir {
        cmd.args(["-ToolsDir", &dir.display().to_string()]);
    }
    if force {
        cmd.arg("-Force");
    }

    let status = cmd.status().await?;
    if !status.success() {
        bail!("fetch-tools.ps1 exited with code {:?}", status.code());
    }
    Ok(())
}

fn load_job_spec(path: &Path) -> Result<JobSpec> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read JobSpec: {}", path.display()))?;
    let spec: JobSpec = serde_json::from_str(&raw)
        .with_context(|| format!("Invalid JobSpec JSON in: {}", path.display()))?;
    Ok(spec)
}

async fn execute_job_spec(
    tc_config: ToolchainConfig,
    spec: JobSpec,
    dry_run: bool,
    max_parallel_cpu: usize,
    max_parallel_gpu: Option<usize>,
    enable_streaming_pipe: bool,
) -> Result<()> {
    let manager = ToolchainManager::new(tc_config);
    let runner = JobRunner::new(manager.resolve_paths())
        .with_parallelism(max_parallel_cpu, max_parallel_gpu)
        .with_streaming_pipe(enable_streaming_pipe);

    if dry_run {
        let ctx = runner.inspect_and_validate(&spec).await?;
        print_validation_report(&ctx.validation);
        if !ctx.validation.is_valid {
            bail!("Pre-flight validation failed");
        }
        let planned = runner.build_plan(&spec, &ctx, false).await?;
        println!();
        print_dag_plan(&planned.dag.to_protocol_plan(), &planned.warnings);
        return Ok(());
    }

    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let (cancel_tx, cancel_rx) = watch::channel(false);

    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[CTRL+C] Cancelling job and terminating child processes...");
            let _ = cancel_tx.send(true);
        }
    });

    let logger_task = spawn_cli_event_logger(event_rx);
    let res = runner.execute(&spec, event_tx, cancel_rx).await;
    let _ = logger_task.await;

    match res {
        Ok(outcome) => {
            if let Some(ver) = outcome.verification {
                print_post_mux_verification(&ver);
            }
            Ok(())
        }
        Err(JobRunError::ValidationFailed(report)) => {
            print_validation_report(&report);
            bail!("Execution blocked by pre-flight validation");
        }
        Err(e) => Err(e.into()),
    }
}

fn spawn_cli_event_logger(
    mut rx: mpsc::UnboundedReceiver<JobEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                JobEvent::JobStarted {
                    job_id,
                    total_nodes,
                } => {
                    println!("=== NexusMuxer (NexMux) — Job {job_id} ({total_nodes} nodes) ===");
                }
                JobEvent::NodeStarted {
                    node_id,
                    label,
                    reused_from_cache,
                    ..
                } => {
                    if reused_from_cache {
                        println!("  [CACHE] {node_id} — {label} (skipped, output already intact)");
                    } else {
                        println!("  [START] {node_id} — {label}");
                    }
                }
                JobEvent::NodeProgress {
                    node_id,
                    percent,
                    eta_seconds,
                    ..
                } => {
                    let eta = eta_seconds
                        .map(|s| format!("ETA {s}s"))
                        .unwrap_or_else(|| "ETA --".into());
                    print!("\r  [PROG ] {node_id}: {percent:5.1}% ({eta})        ");
                    let _ = std::io::stdout().flush();
                }
                JobEvent::NodeCompleted {
                    node_id,
                    elapsed_ms,
                    ..
                } => {
                    println!(
                        "\r  [DONE ] {node_id} completed in {:.2}s              ",
                        elapsed_ms as f64 / 1000.0
                    );
                }
                JobEvent::LogLine { level, message, .. } => {
                    if matches!(level, LogLevel::Warn | LogLevel::Error) {
                        println!("\n  [{level:?}] {message}");
                    }
                }
                JobEvent::JobFinished {
                    status,
                    elapsed_ms,
                    output_path,
                    error,
                    ..
                } => {
                    println!(
                        "\nJob Status: {:?} in {:.2}s",
                        status,
                        elapsed_ms as f64 / 1000.0
                    );
                    if let Some(p) = output_path {
                        println!("Output:     {}", p.display());
                    }
                    if let Some(err) = error {
                        eprintln!("Details:    {err}");
                    }
                    if status == JobTerminalStatus::Cancelled {
                        println!("All child processes were terminated by the Job Object.");
                    }
                }
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_dag_test(
    tc_config: ToolchainConfig,
    input: PathBuf,
    output: PathBuf,
    scratch_dir: Option<PathBuf>,
    job_id: Option<String>,
    parallel_audio: bool,
    keep_scratch: bool,
    dry_run: bool,
    max_parallel_cpu: usize,
    max_parallel_gpu: Option<usize>,
) -> Result<()> {
    let manager = ToolchainManager::new(tc_config);
    let paths = manager.resolve_paths();

    let Some(mkvmerge_bin) = paths.get(&ToolKind::MkvMerge).cloned() else {
        bail!("mkvmerge.exe not found in toolchain");
    };

    let inspector = MediaInspector::new(paths.clone());
    let hw_prober = HardwareProber::new(paths.clone());
    let (graph, hw) = tokio::join!(inspector.inspect(&input), hw_prober.probe());
    let graph = graph?;

    let gpu_slots = max_parallel_gpu
        .unwrap_or(hw.recommended_max_gpu_jobs)
        .max(1);

    let scratch_root = scratch_dir.unwrap_or_else(std::env::temp_dir);
    let job_id = job_id.unwrap_or_else(ScratchManager::generate_job_id);
    let scratch_preview = ScratchManager::new(&scratch_root, &job_id);
    let workspace = scratch_preview.workspace_dir().to_path_buf();

    let mut nodes = Vec::new();

    let mkv_part = ScratchManager::part_path_preserving_ext(&output);
    nodes.push(ExecutableNode {
        id: "remux_mkv".into(),
        label: "Bit-exact MKV remux (mkvmerge)".into(),
        tool: ToolKind::MkvMerge,
        resource: NodeResource::CpuIo,
        program: mkvmerge_bin,
        args: vec![
            "--ui-language".into(),
            "en".into(),
            "-o".into(),
            mkv_part.display().to_string(),
            input.display().to_string(),
        ],
        working_dir: None,
        pipe_producer: None,
        depends_on: Vec::new(),
        expected_outputs: vec![output.clone()],
        atomic_commits: vec![(mkv_part, output.clone())],
        duration_hint_ms: graph.duration_ms,
    });

    if parallel_audio {
        let Some(ffmpeg_bin) = paths.get(&ToolKind::Ffmpeg).cloned() else {
            bail!("ffmpeg.exe not found for --parallel-audio");
        };
        if let Some(audio_track) = graph.tracks.iter().find(|t| t.kind == TrackKind::Audio) {
            let stream_idx = audio_track.ffprobe_stream_index.unwrap_or(0);
            let audio_final = workspace.join("audio_track0.ac3");
            let audio_part = ScratchManager::part_path_preserving_ext(&audio_final);

            nodes.push(ExecutableNode {
                id: "extract_audio_ac3".into(),
                label: "Parallel Audio transcode -> AC3 640k (ffmpeg)".into(),
                tool: ToolKind::Ffmpeg,
                resource: NodeResource::CpuIo,
                program: ffmpeg_bin,
                args: vec![
                    "-y".into(),
                    "-i".into(),
                    input.display().to_string(),
                    "-map".into(),
                    format!("0:{stream_idx}"),
                    "-c:a".into(),
                    "ac3".into(),
                    "-b:a".into(),
                    "640k".into(),
                    audio_part.display().to_string(),
                ],
                working_dir: None,
                pipe_producer: None,
                depends_on: Vec::new(),
                expected_outputs: vec![audio_final.clone()],
                atomic_commits: vec![(audio_part, audio_final)],
                duration_hint_ms: graph.duration_ms,
            });
        }
    }

    let plan = DagExecutionPlan {
        job_id: job_id.clone(),
        scratch_root: scratch_root.clone(),
        final_output_path: Some(output.clone()),
        demux_output_dir: None,
        bluray_folder_output: None,
        cleanup_policy: if keep_scratch {
            CleanupPolicy::KeepAllIntermediates
        } else {
            CleanupPolicy::AlwaysDelete
        },
        max_parallel_cpu,
        max_parallel_gpu: gpu_slots,
        priority: ProcessPriority::BelowNormal,
        nodes,
    };

    plan.validate()?;

    if dry_run {
        let proto = plan.to_protocol_plan();
        println!("{}", serde_json::to_string_pretty(&proto)?);
        return Ok(());
    }

    let free_out = free_disk_space_bytes(&output).unwrap_or(0);
    let free_scratch = free_disk_space_bytes(&scratch_root).unwrap_or(0);

    println!("=== NexusMuxer (NexMux) — DAG Engine Test ===");
    println!("Job ID:         {job_id}");
    println!("Workspace:      {}", workspace.display());
    println!(
        "Concurrency:    CPU/IO={} | GPU={} (HW={} | CUDA={} | QSV={} | AMF={})",
        max_parallel_cpu.max(1),
        gpu_slots,
        yes_no(hw.has_any_gpu()),
        yes_no(hw.cuda_available),
        yes_no(hw.qsv_available),
        yes_no(hw.amf_available),
    );
    println!(
        "Free space:     Output {:.2} GiB | Scratch {:.2} GiB",
        free_out as f64 / (1024.0 * 1024.0 * 1024.0),
        free_scratch as f64 / (1024.0 * 1024.0 * 1024.0)
    );

    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let (cancel_tx, cancel_rx) = watch::channel(false);

    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[CTRL+C] Cancelling job and terminating child processes...");
            let _ = cancel_tx.send(true);
        }
    });

    let logger_task = spawn_cli_event_logger(event_rx);
    let exec_res = DagExecutor::execute(plan, event_tx, cancel_rx).await;
    let _ = logger_task.await;
    exec_res?;
    Ok(())
}

#[inline(never)]
fn export_all_schemas(out: &Path) -> Result<()> {
    std::fs::create_dir_all(out)?;
    write_schema_for::<MediaGraph>(out, "MediaGraph.schema.json")?;
    write_schema_for::<JobSpec>(out, "JobSpec.schema.json")?;
    write_schema_for::<DagPlan>(out, "DagPlan.schema.json")?;
    write_schema_for::<ValidationReport>(out, "ValidationReport.schema.json")?;
    write_schema_for::<JobEvent>(out, "JobEvent.schema.json")?;
    write_schema_for::<ToolchainStatus>(out, "ToolchainStatus.schema.json")?;
    write_schema_for::<HardwareCapabilities>(out, "HardwareCapabilities.schema.json")?;
    write_schema_for::<AutoCropResult>(out, "AutoCropResult.schema.json")?;
    write_schema_for::<IpcRequest>(out, "IpcRequest.schema.json")?;
    write_schema_for::<IpcMessage>(out, "IpcMessage.schema.json")?;
    write_schema_for::<AnalysisProgressEvent>(out, "AnalysisProgressEvent.schema.json")?;
    write_schema_for::<PresetInfo>(out, "PresetInfo.schema.json")?;
    write_schema_for::<CustomPresetSpec>(out, "CustomPresetSpec.schema.json")?;
    write_schema_for::<PresetApplyResult>(out, "PresetApplyResult.schema.json")?;
    write_schema_for::<BatchScanResult>(out, "BatchScanResult.schema.json")?;
    write_schema_for::<BatchSubmitResult>(out, "BatchSubmitResult.schema.json")?;
    write_schema_for::<JobSummary>(out, "JobSummary.schema.json")?;
    write_schema_for::<DvFelAnalysis>(out, "DvFelAnalysis.schema.json")?;
    write_schema_for::<DynamicHdrStats>(out, "DynamicHdrStats.schema.json")?;
    write_schema_for::<RpuEditResult>(out, "RpuEditResult.schema.json")?;
    write_schema_for::<DynamicHdrPlotExportResult>(out, "DynamicHdrPlotExportResult.schema.json")?;
    Ok(())
}

#[inline(never)]
fn write_schema_for<T: schemars::JsonSchema>(dir: &Path, filename: &str) -> Result<()> {
    let schema = schema_for!(T);
    let target = dir.join(filename);
    let content = serde_json::to_string_pretty(&schema)?;
    std::fs::write(target, content)?;
    Ok(())
}

fn print_batch_scan(scan: &BatchScanResult) {
    println!(
        "=== NexusMuxer (NexMux) — Batch Scan ({} files, {:.2} GiB) ===",
        scan.items.len(),
        scan.total_size_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    );
    println!("Input dir:  {}", scan.input_dir.display());
    println!("Output dir: {}", scan.output_dir.display());
    println!(
        "Preset:     {} | Recursive: {}",
        scan.preset_id,
        yes_no(scan.recursive)
    );
    for (idx, item) in scan.items.iter().enumerate() {
        println!(
            "  {:>3}. {} ({:.2} GiB) -> {}",
            idx + 1,
            item.relative_path.display(),
            item.file_size_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            item.suggested_output_path.display()
        );
    }
}

fn print_presets_list(presets: &[PresetInfo]) {
    println!("=== NexusMuxer (NexMux) — Smart Presets ({}) ===", presets.len());
    for p in presets {
        let mut tags = Vec::new();
        if p.is_custom {
            tags.push("CUSTOM");
        }
        if p.requires_gpu {
            tags.push("GPU");
        }
        if p.is_demux {
            tags.push("DEMUX");
        }
        let flags = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join(" | "))
        };
        println!("\n  * {} ({:?}){flags}", p.id, p.category);
        println!("    Name:        {}", p.name);
        println!("    Description: {}", p.description);
        println!("    Output:      {}", p.target_hint);
    }
}

fn print_preset_applied(res: &PresetApplyResult, saved_to: Option<&Path>) {
    println!("=== NexusMuxer (NexMux) — Preset Applied: {} ===", res.preset_id);
    println!("Job ID: {}", res.job_spec.job_id);
    if let Some(p) = saved_to {
        println!("JobSpec saved to: {}", p.display());
    }
    println!("\nRule Engine decisions ({}):", res.decisions.len());
    for d in &res.decisions {
        println!("  - {d}");
    }
    if !res.warnings.is_empty() {
        println!("\nWarnings:");
        for w in &res.warnings {
            println!("  - {w}");
        }
    }
}

fn print_validation_report(r: &ValidationReport) {
    println!("=== NexusMuxer (NexMux) — Pre-Flight Validation ===");
    println!(
        "Status: {} | Estimated scratch: {:.2} GiB | Estimated output: {:.2} GiB",
        if r.is_valid { "VALID" } else { "INVALID" },
        r.estimated_peak_scratch_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        r.estimated_output_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    );
    if r.issues.is_empty() {
        println!("No issues detected.");
        return;
    }
    println!("\nIssues ({}):", r.issues.len());
    for issue in &r.issues {
        let tag = match issue.severity {
            IssueSeverity::Error => "[ERR ]",
            IssueSeverity::Warning => "[WARN]",
            IssueSeverity::Info => "[INFO]",
        };
        println!("  {tag} [{}] {}", issue.code, issue.message);
        if let Some(fix) = &issue.suggested_fix {
            println!("         Suggestion: {fix}");
        }
    }
}

fn print_dag_plan(plan: &DagPlan, warnings: &[String]) {
    println!("=== NexusMuxer (NexMux) — DAG Plan ({}) ===", plan.job_id);
    println!("Scratch workspace: {}", plan.scratch_workspace.display());
    println!("Nodes ({}):", plan.nodes.len());
    for (idx, n) in plan.nodes.iter().enumerate() {
        let deps = if n.depends_on.is_empty() {
            "none".to_string()
        } else {
            n.depends_on.join(", ")
        };
        println!(
            "  {}. [{}] {:?} | {} ({})",
            idx + 1,
            n.id,
            n.resource,
            n.label,
            n.tool
        );
        println!("     Depends on: {deps}");
        println!("     Command:    {}", n.command_preview.join(" "));
        for out in &n.expected_outputs {
            println!("     Output:     {}", out.display());
        }
    }
    if !warnings.is_empty() {
        println!("\nPlanner warnings:");
        for w in warnings {
            println!("  - {w}");
        }
    }
}

fn print_post_mux_verification(ver: &PostMuxVerification) {
    println!("\n=== Post-Mux Verification ===");
    println!(
        "File: {} | {:.2} GiB | Tracks: {}",
        ver.output_graph.path.display(),
        ver.output_graph.file_size_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        ver.output_graph.tracks.len()
    );
    if ver.warnings.is_empty() {
        println!("Verification result: OK (no anomalies detected)");
    } else {
        println!("Verification warnings:");
        for w in &ver.warnings {
            println!("  - {w}");
        }
    }
}

fn print_doctor_report(status: &ToolchainStatus) {
    println!("=== NexusMuxer (NexMux) — Toolchain Doctor ===");
    println!(
        "Core Status: {}\n",
        if status.core_ready {
            "READY"
        } else {
            "INCOMPLETE (one or more core tools are missing)"
        }
    );

    for tool in &status.tools {
        let badge = if tool.available {
            "[OK]  "
        } else if tool.required_core {
            "[MISS]"
        } else {
            "[OPT] "
        };

        let ver = tool.version.as_deref().unwrap_or("-");
        let path = tool
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".to_string());

        println!("{badge} {:<18} | {ver}", tool.filename);
        println!("       Path:  {path} ({:?})", tool.source);
        if let Some(err) = &tool.error {
            println!("       Error: {err}");
        }
    }
}

fn print_hardware_report(hw: &HardwareCapabilities) {
    println!("=== NexusMuxer (NexMux) — GPU Hardware Capabilities ===");
    println!(
        "NVIDIA:  CUDA={} | NVDEC={} | NVENC={} | NVEncC={} | FFmpeg NVENC={} | FFmpeg CUDA={}",
        yes_no(hw.cuda_available),
        yes_no(hw.nvdec_available),
        yes_no(hw.nvenc_available),
        yes_no(hw.nvencc_available),
        yes_no(hw.ffmpeg_nvenc_available),
        yes_no(hw.ffmpeg_cuda_hwaccel),
    );
    println!(
        "Intel:   QSV={} | QSVEncC={} | FFmpeg QSV={}",
        yes_no(hw.qsv_available),
        yes_no(hw.qsvencc_available),
        yes_no(hw.ffmpeg_qsv_hwaccel),
    );
    println!(
        "AMD:     AMF={} | VCEEncC={} | FFmpeg AMF={}",
        yes_no(hw.amf_available),
        yes_no(hw.vceencc_available),
        yes_no(hw.ffmpeg_amf_hwaccel),
    );
    println!("Windows: FFmpeg D3D11VA={}", yes_no(hw.ffmpeg_d3d11va_hwaccel));

    if let Some(drv) = &hw.driver_version {
        println!("NVIDIA Driver: {drv}");
    }
    if let Some(drv) = &hw.intel_driver_version {
        println!("Intel Driver:  {drv}");
    }
    if let Some(drv) = &hw.amd_driver_version {
        println!("AMD Driver:    {drv}");
    }
    println!(
        "Recommended parallel GPU jobs: {}",
        hw.recommended_max_gpu_jobs
    );

    if hw.gpus.is_empty() {
        println!("Detected GPUs: none");
    } else {
        println!("\nDetected GPUs ({}):", hw.gpus.len());
        for g in &hw.gpus {
            let vram = g
                .vram_mb
                .map(|m| format!("{m} MB"))
                .unwrap_or_else(|| "VRAM n/a".into());
            let drv = g
                .driver_version
                .as_deref()
                .map(|d| format!(", driver {d}"))
                .unwrap_or_default();
            println!(
                "  [{}] #{} {} ({vram}{drv})",
                g.vendor.display_name(),
                g.device_id,
                g.name
            );
            println!(
                "     Encode: H.264: {} | HEVC: {} | HEVC 10-bit: {} | AV1: {} | DV/HDR10+: {}",
                yes_no(g.supports_h264),
                yes_no(g.supports_hevc),
                yes_no(g.supports_hevc_10bit),
                yes_no(g.supports_av1),
                yes_no(g.supports_dynamic_hdr_encode),
            );
            println!(
                "     Decode: H.264: {} | HEVC 10-bit: {} | AV1: {} | VP9: {}",
                yes_no(g.supports_h264_decode),
                yes_no(g.supports_hevc_10bit_decode),
                yes_no(g.supports_av1_decode),
                yes_no(g.supports_vp9_decode),
            );
        }
    }

    if !hw.warnings.is_empty() {
        println!("\nHardware warnings:");
        for w in &hw.warnings {
            println!("  - {w}");
        }
    }
}

fn print_crop_report(r: &AutoCropResult) {
    println!("=== NexusMuxer (NexMux) — Auto-Crop Detection ===");
    println!(
        "Source: {}x{} | Active area: {}x{}",
        r.source_width, r.source_height, r.active_width, r.active_height
    );
    println!(
        "Detected borders (L5 / GPU crop): Top={} Bottom={} Left={} Right={}",
        r.crop.top, r.crop.bottom, r.crop.left, r.crop.right
    );
    let decoder_label = match r.hwaccel_used.as_deref() {
        Some("cuda") => "NVIDIA NVDEC (CUDA)",
        Some("d3d11va") => "GPU Hardware (D3D11VA)",
        Some("qsv") => "Intel QuickSync (QSV)",
        Some(other) => other,
        None if r.used_cuda => "NVIDIA NVDEC (CUDA)",
        None => "CPU software",
    };
    println!(
        "Decoding: {} | Valid frames analyzed: {}",
        decoder_label, r.samples_analyzed
    );
    if !r.warnings.is_empty() {
        println!("Warnings:");
        for w in &r.warnings {
            println!("  - {w}");
        }
    }
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "YES"
    } else {
        "NO"
    }
}

fn print_media_graph(g: &MediaGraph) {
    println!("=== NexusMuxer (NexMux) — MediaGraph ===");
    println!("File:        {}", g.path.display());
    println!(
        "Container:   {:?} | Size: {:.2} GiB ({} B)",
        g.container,
        g.file_size_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        g.file_size_bytes
    );
    if let Some(dur) = g.duration_ms {
        let secs = dur / 1000;
        println!(
            "Duration:    {:02}:{:02}:{:02} | Chapters: {} | Attachments: {}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60,
            g.chapters.len(),
            g.attachments_count
        );
    }
    if let Some(br) = g.overall_bitrate_bps {
        println!("Total rate:  {:.2} Mbps", br as f64 / 1_000_000.0);
    }
    if let Some(title) = &g.title {
        println!("Title:       {title}");
    }

    println!("\nTracks ({}):", g.tracks.len());
    for t in &g.tracks {
        let lang = t.language.as_deref().unwrap_or("und");
        let cid = t
            .container_track_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "-".into());
        let mut flags = Vec::new();
        if t.is_default {
            flags.push("DEFAULT");
        }
        if t.is_forced {
            flags.push("FORCED");
        }
        if t.flags.commentary {
            flags.push("COMMENTARY");
        }
        if t.flags.hearing_impaired {
            flags.push("SDH");
        }
        if t.flags.visual_impaired {
            flags.push("AD");
        }
        if t.flags.text_descriptions {
            flags.push("TEXT_DESC");
        }
        if t.flags.original {
            flags.push("ORIGINAL");
        }
        if !t.flags.enabled {
            flags.push("DISABLED");
        }
        if t.delay_ms != 0 {
            flags.push("DELAY");
        }
        let flags_str = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(", "))
        };

        println!(
            "  #{:<2} [{:?}] ID:{:<3} | {:<4} | {} ({}){flags_str}",
            t.index, t.kind, cid, lang, t.codec_name, t.codec_id
        );

        match &t.details {
            TrackDetails::Video(v) => {
                let fps = v
                    .frame_rate
                    .map(|r| {
                        format!(
                            "{}/{} ({:.3} fps)",
                            r.num,
                            r.den,
                            r.num as f64 / r.den as f64
                        )
                    })
                    .unwrap_or_else(|| "?".into());
                let depth = v
                    .bit_depth
                    .map(|b| format!("{b}-bit"))
                    .unwrap_or_else(|| "?-bit".into());
                println!("       {}x{} | {depth} | {fps}", v.width, v.height);

                let mut hdr_badges = Vec::new();
                if let Some(dv) = &v.hdr.dolby_vision {
                    let el = dv
                        .enhancement_layer
                        .map(|e| format!(" EL:{e:?}"))
                        .unwrap_or_default();
                    let cs = dv
                        .codec_string
                        .as_deref()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    hdr_badges.push(format!("Dolby Vision {:?}{cs}{el}", dv.profile));
                }
                if v.hdr.has_hdr10_plus {
                    hdr_badges.push("HDR10+".into());
                } else if v.hdr.is_hdr10 {
                    hdr_badges.push("HDR10".into());
                }
                if v.hdr.is_hlg {
                    hdr_badges.push("HLG".into());
                }
                if !hdr_badges.is_empty() {
                    println!("       HDR: {}", hdr_badges.join(" + "));
                }
                if v.hdr.max_cll.is_some() || v.hdr.max_fall.is_some() {
                    println!(
                        "       Luminance: MaxCLL={:?} nits | MaxFALL={:?} nits",
                        v.hdr.max_cll, v.hdr.max_fall
                    );
                }
            }
            TrackDetails::Audio(a) => {
                let sr = a
                    .sample_rate_hz
                    .map(|hz| format!("{hz} Hz"))
                    .unwrap_or_else(|| "?".into());
                let br = t
                    .bitrate_bps
                    .map(|b| format!("{} kbps", b / 1000))
                    .unwrap_or_else(|| "VBR/lossless".into());
                let mut tags = Vec::new();
                if a.is_lossless {
                    tags.push("Lossless");
                }
                if a.has_atmos {
                    tags.push("Atmos");
                }
                if a.has_dts_x {
                    tags.push("DTS:X");
                }
                let tag_str = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" | {}", tags.join(" + "))
                };
                println!(
                    "       {} ch ({}) | {sr} | {br}{tag_str}",
                    a.channels,
                    a.channel_layout.as_deref().unwrap_or("-"),
                );
                if let Some(dn) = a.dialnorm_db {
                    println!("       DialNorm: {dn} dB");
                }
            }
            TrackDetails::Subtitle(s) => {
                println!(
                    "       Format: {:?} ({})",
                    s.format,
                    if s.is_graphical { "graphical" } else { "text" }
                );
            }
            TrackDetails::Chapters(c) => {
                println!("       {} chapters ({})", c.count, c.format);
            }
            TrackDetails::Attachment(a) => {
                let kind_label = if a.is_cover_art {
                    "Cover Art"
                } else {
                    "Attachment"
                };
                let dims = match (a.width, a.height) {
                    (Some(w), Some(h)) => format!(" | {w}x{h}"),
                    _ => String::new(),
                };
                let mime = a.mime_type.as_deref().unwrap_or("-");
                println!("       {kind_label}: {} ({mime}){dims}", a.file_name);
            }
        }
        if let Some(title) = &t.title {
            println!("       Title:  {title}");
        }
        if t.delay_ms != 0 {
            println!("       Delay:  {} ms", t.delay_ms);
        }
    }

    if !g.probe_warnings.is_empty() {
        println!("\nProbe warnings:");
        for w in &g.probe_warnings {
            println!("  - {w}");
        }
    }
}

fn print_dv_fel_analysis(r: &DvFelAnalysis) {
    println!("=== NexusMuxer (NexMux) — DV Profile 7 FEL Analysis ===");
    println!("File:            {}", r.path.display());
    println!(
        "Profile / EL:    {:?} / {}",
        r.source_profile,
        r.el_type.as_deref().unwrap_or("?")
    );
    println!("Classification:  {:?}", r.classification);
    println!("Recommendation:  {:?}", r.recommended_action);
    println!(
        "Scan mode:       {} | Pixel verified: {} | Frames sampled: {}",
        if r.deep_scan { "Deep (full RPU)" } else { "Quick (10 windows)" },
        yes_no(r.pixel_verified),
        r.total_frames_sampled
    );
    if let Some(peak) = r.global_l1_max_nits {
        println!(
            "Peak L1 / BL:    {peak:.1} nits / {:?} nits (excess: {:?} nits)",
            r.bl_declared_peak_nits, r.peak_excess_nits
        );
    }
    println!(
        "Flags:           non_identity_mapping={} | mmr_chroma={} | active_nlq={}",
        yes_no(r.has_non_identity_mapping),
        yes_no(r.has_mmr_chroma),
        yes_no(r.has_active_nlq)
    );
    println!("Summary:         {}", r.summary);
    if !r.warnings.is_empty() {
        println!("Warnings:");
        for w in &r.warnings {
            println!("  - {w}");
        }
    }
}

fn print_dynamic_hdr_stats(s: &DynamicHdrStats) {
    println!("=== NexusMuxer (NexMux) — Dynamic HDR Diagnostics ===");
    println!("File:      {}", s.path.display());
    if let Some(dv) = &s.dovi_rpu {
        println!(
            "Dolby Vision: Profile {:?} ({}) | {} | {} frames | {} scenes",
            dv.profile,
            dv.el_type.as_deref().unwrap_or("SL"),
            dv.cm_version,
            dv.total_frames,
            dv.scene_count
        );
        println!(
            "Fake DV check: {:?} (L1 max range: {:.1} nits, avg range: {:.1} nits)",
            dv.fake_dv.verdict, dv.fake_dv.l1_max_range_nits, dv.fake_dv.l1_avg_range_nits
        );
        if let Some(l1) = &dv.l1_summary {
            println!(
                "L1 Luminance:  min {:.2} / avg {:.2} / max {:.1} nits (p99: {:.1}, p99.9: {:.1})",
                l1.min_nits, l1.avg_nits, l1.max_nits, l1.peak_99_nits, l1.peak_999_nits
            );
        }
        println!("L2 targets:    {:?}", dv.l2_targets_nits);
        println!("L8 targets:    {:?}", dv.l8_targets_nits);
    }
    if let Some(h) = &s.hdr10_plus {
        println!(
            "HDR10+:        {} frames | {} scenes | peak {:.1} nits | avg {:.1} nits | static={}",
            h.total_frames,
            h.scene_count,
            h.max_scl_peak_nits,
            h.avg_nits,
            yes_no(h.is_likely_static)
        );
    }
    if !s.warnings.is_empty() {
        println!("Warnings:");
        for w in &s.warnings {
            println!("  - {w}");
        }
    }
}

fn print_rpu_edit_result(r: &RpuEditResult) {
    println!("=== NexusMuxer (NexMux) — RPU Metadata Studio ===");
    println!("Input:   {}", r.input_path.display());
    println!("Output:  {} ({} bytes)", r.output_path.display(), r.output_size_bytes);
    println!("Changes:");
    for c in &r.changes_applied {
        println!("  - {c}");
    }
    println!(
        "Before:  P{:?} {} | {} frames | L6={:?}/{:?}/{:?}/{:?}",
        r.before.profile,
        r.before.cm_version,
        r.before.total_frames,
        r.before.l6_max_dml,
        r.before.l6_min_dml,
        r.before.l6_max_cll,
        r.before.l6_max_fall
    );
    println!(
        "After:   P{:?} {} | {} frames | L6={:?}/{:?}/{:?}/{:?}",
        r.after.profile,
        r.after.cm_version,
        r.after.total_frames,
        r.after.l6_max_dml,
        r.after.l6_min_dml,
        r.after.l6_max_cll,
        r.after.l6_max_fall
    );
    if !r.warnings.is_empty() {
        println!("Warnings:");
        for w in &r.warnings {
            println!("  - {w}");
        }
    }
}
