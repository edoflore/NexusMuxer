import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AnalysisProgressEvent,
  AppMeta,
  AppSettings,
  AutoCropResult,
  BatchScanResult,
  BatchSubmitResult,
  CustomPresetSpec,
  DaemonConnectionInfo,
  DaemonStatusEvent,
  DagPlan,
  DvFelAnalysis,
  DynamicHdrPlotExportResult,
  DynamicHdrPlotKind,
  DynamicHdrStats,
  HardwareCapabilities,
  IpcRequest,
  IpcResult,
  JobEvent,
  JobSpec,
  JobSummary,
  MediaGraph,
  MkvHeaderPatchResult,
  MkvHeaderPatchSpec,
  PresetApplyResult,
  PresetInfo,
  RpuEditResult,
  RpuStudioEditSpec,
  ThemePreference,
  ToolchainStatus,
  TrackAutoNamerConfig,
  UpdateCheckResult,
  UpdateInstallResult,
  UpdateProgressEvent,
  UpdateReleaseInfo,
  ValidationReport,
  VisionLlmAddonStatus,
  OcrAddonProgressEvent,
} from "../types/ipc";

type IpcDataByType = {
  [K in IpcResult as K["type"]]: K["data"];
};

async function ipcCall<TType extends keyof IpcDataByType>(
  method: IpcRequest,
  expectedType: TType
): Promise<IpcDataByType[TType]> {
  const res = await invoke<IpcResult>("ipc_call", { method });
  if (res.type !== expectedType) {
    throw new Error(`Unexpected IPC response: expected '${expectedType}', received '${res.type}'`);
  }
  return (res as unknown as { data: IpcDataByType[TType] }).data;
}

export const ipcApi = {
  getAppMeta: () => invoke<AppMeta>("get_app_meta"),
  getAppSettings: () => invoke<AppSettings>("get_app_settings"),
  saveAppSettings: (
    settings:
      | {
          language?: string;
          theme?: ThemePreference;
          auto_check_updates?: boolean;
          clean_temp_on_failure?: boolean;
          cleanup_policy?: import("../types/ipc").CleanupPolicy;
          scratch_dir?: string;
          skipped_update_version?: string;
          auto_namer?: TrackAutoNamerConfig | null;
          default_parallel_cpu?: number;
          default_parallel_gpu?: number;
        }
      | string
  ) =>
    invoke<AppSettings>("save_app_settings", {
      settings: typeof settings === "string" ? { language: settings } : settings,
    }),
  checkForUpdates: (manual = false) =>
    invoke<UpdateCheckResult>("check_for_updates", { manual }),
  downloadAndInstallUpdate: (release: UpdateReleaseInfo) =>
    invoke<UpdateInstallResult>("download_and_install_update", { release }),
  cancelUpdateDownload: () => invoke<void>("cancel_update_download"),
  openReleaseUrl: (url: string) => invoke<void>("open_release_url", { url }),
  setTaskbarProgress: (
    status: "none" | "normal" | "indeterminate" | "paused" | "error",
    progress?: number
  ) =>
    invoke<void>("set_taskbar_progress", {
      status,
      progress: progress != null ? Math.max(0, Math.min(100, Math.round(progress))) : null,
    }),
  setWindowTheme: (theme: ThemePreference) =>
    invoke<void>("set_window_theme", { theme }),
  getSystemTheme: () => invoke<"dark" | "light">("get_system_theme"),
  connectDaemon: () => invoke<DaemonConnectionInfo>("ipc_connect_or_start"),
  reconnectDaemon: () => invoke<DaemonConnectionInfo>("ipc_reconnect"),
  shutdownOwnedDaemon: (force: boolean) =>
    invoke<boolean>("shutdown_owned_daemon", { force }),

  openPathInExplorer: (path: string) =>
    invoke<void>("open_path_in_explorer", { path }),
  saveJobSpecFile: (path: string, spec: JobSpec) =>
    invoke<void>("save_job_spec_file", { path, spec }),
  loadJobSpecFile: (path: string) =>
    invoke<JobSpec>("load_job_spec_file", { path }),

  ping: () => ipcCall({ method: "ping" }, "pong"),
  getToolchain: () => ipcCall({ method: "get_toolchain" }, "toolchain"),
  getHardware: () => ipcCall({ method: "get_hardware" }, "hardware"),
  refreshHardware: () => ipcCall({ method: "refresh_hardware" }, "hardware"),
  probe: (path: string): Promise<MediaGraph> =>
    ipcCall({ method: "probe", params: { path } }, "media_graph"),
  cropDetect: (
    path: string,
    prefer_cuda?: boolean | null,
    prefer_hwaccel?: boolean | null
  ): Promise<AutoCropResult> =>
    ipcCall(
      {
        method: "crop_detect",
        params: {
          path,
          prefer_cuda: prefer_cuda ?? null,
          prefer_hwaccel: prefer_hwaccel ?? null,
        },
      },
      "auto_crop"
    ),

  inspectDvFel: (
    path: string,
    deep_scan = false,
    pixel_verify = false
  ): Promise<DvFelAnalysis> =>
    ipcCall(
      {
        method: "inspect_dv_fel",
        params: { path, deep_scan, pixel_verify },
      },
      "dv_fel_analysis"
    ),

  inspectDynamicHdrStats: (
    path: string,
    max_points?: number | null
  ): Promise<DynamicHdrStats> =>
    ipcCall(
      {
        method: "inspect_dynamic_hdr_stats",
        params: { path, max_points: max_points ?? null },
      },
      "dynamic_hdr_stats"
    ),

  cancelAnalysis: (request_id?: string | null) =>
    ipcCall(
      { method: "cancel_analysis", params: { request_id: request_id ?? null } },
      "analysis_cancelled"
    ),

  editRpuMetadata: (spec: RpuStudioEditSpec): Promise<RpuEditResult> =>
    ipcCall({ method: "edit_rpu_metadata", params: { spec } }, "rpu_edited"),

  exportDynamicHdrPlot: (params: {
    input_path: string;
    output_path: string;
    plot_kind: DynamicHdrPlotKind;
    target_nits?: number | null;
  }): Promise<DynamicHdrPlotExportResult> =>
    ipcCall(
      {
        method: "export_dynamic_hdr_plot",
        params: {
          ...params,
          target_nits: params.target_nits ?? null,
        },
      },
      "dynamic_hdr_plot_exported"
    ),

  listPresets: (): Promise<PresetInfo[]> =>
    ipcCall({ method: "list_presets" }, "presets"),
  getCustomPreset: (preset_id: string): Promise<CustomPresetSpec | null> =>
    ipcCall({ method: "get_custom_preset", params: { preset_id } }, "custom_preset"),
  saveCustomPreset: (preset: CustomPresetSpec): Promise<PresetInfo> =>
    ipcCall({ method: "save_custom_preset", params: { preset } }, "custom_preset_saved"),
  deleteCustomPreset: (preset_id: string) =>
    ipcCall(
      { method: "delete_custom_preset", params: { preset_id } },
      "custom_preset_deleted"
    ),
  applyPreset: (params: {
    preset_id: string;
    inputs: string[];
    output_path: string;
    preferred_languages?: string[] | null;
    scratch_dir?: string | null;
    cleanup_policy?: import("../types/ipc").CleanupPolicy | null;
  }): Promise<PresetApplyResult> =>
    ipcCall({ method: "apply_preset", params }, "preset_applied"),

  scanBatch: (params: {
    input_dir: string;
    output_dir: string;
    preset_id: string;
    recursive?: boolean;
    extensions?: string[] | null;
  }): Promise<BatchScanResult> =>
    ipcCall({ method: "scan_batch", params }, "batch_scanned"),

  submitBatch: (params: {
    input_dir: string;
    output_dir: string;
    preset_id: string;
    recursive?: boolean;
    extensions?: string[] | null;
    preferred_languages?: string[] | null;
    scratch_dir?: string | null;
    cleanup_policy?: import("../types/ipc").CleanupPolicy | null;
    max_parallel_cpu?: number | null;
    max_parallel_gpu?: number | null;
    enable_streaming_pipe?: boolean | null;
    auto_name_tracks?: TrackAutoNamerConfig | null;
    normalize_bcp47?: boolean;
  }): Promise<BatchSubmitResult> =>
    ipcCall({ method: "submit_batch", params }, "batch_submitted"),

  patchMkvHeaders: (spec: MkvHeaderPatchSpec): Promise<MkvHeaderPatchResult> =>
    ipcCall({ method: "patch_mkv_headers", params: { spec } }, "mkv_headers_patched"),

  revertMkvHeaderPatch: (snapshot_id: string): Promise<MkvHeaderPatchResult> =>
    ipcCall({ method: "revert_mkv_header_patch", params: { snapshot_id } }, "mkv_headers_patched"),

  validateJob: (spec: JobSpec, enable_streaming_pipe = true): Promise<ValidationReport> =>
    ipcCall(
      { method: "validate_job", params: { spec, enable_streaming_pipe } },
      "validation"
    ),

  planJob: (
    spec: JobSpec,
    run_auto_crop = false,
    enable_streaming_pipe = true
  ): Promise<DagPlan> =>
    ipcCall(
      { method: "plan_job", params: { spec, run_auto_crop, enable_streaming_pipe } },
      "plan"
    ),

  submitJob: (params: {
    spec: JobSpec;
    max_parallel_cpu?: number | null;
    max_parallel_gpu?: number | null;
    enable_streaming_pipe?: boolean | null;
    start_immediately?: boolean;
  }): Promise<JobSummary> =>
    ipcCall(
      {
        method: "submit_job",
        params: {
          ...params,
          start_immediately: params.start_immediately ?? false,
        },
      },
      "job_submitted"
    ),

  forceStartJob: (job_id: string) =>
    ipcCall({ method: "force_start_job", params: { job_id } }, "job_force_started"),

  cancelJob: (job_id: string) =>
    ipcCall({ method: "cancel_job", params: { job_id } }, "job_cancelled"),
  getJobStatus: (job_id: string): Promise<JobSummary | null> =>
    ipcCall({ method: "get_job_status", params: { job_id } }, "job_status"),
  listJobs: (): Promise<JobSummary[]> =>
    ipcCall({ method: "list_jobs" }, "jobs_list"),
  clearFinishedJobs: (): Promise<{ removed_count: number }> =>
    ipcCall({ method: "clear_finished_jobs" }, "jobs_cleared"),

  resolveOutputPath: (
    path: string,
    is_directory = false
  ): Promise<{ original_path: string; resolved_path: string; renamed: boolean }> =>
    ipcCall(
      { method: "resolve_output_path", params: { path, is_directory } },
      "output_path_resolved"
    ),

  getVisionLlmAddonStatus: () =>
    invoke<VisionLlmAddonStatus>("get_vision_llm_addon_status"),
  installVisionLlmAddon: () =>
    invoke<VisionLlmAddonStatus>("install_vision_llm_addon"),
  cancelVisionLlmAddonInstall: () =>
    invoke<void>("cancel_vision_llm_addon_install"),
  uninstallVisionLlmAddon: () =>
    invoke<VisionLlmAddonStatus>("uninstall_vision_llm_addon"),

  onJobEvent: (cb: (ev: JobEvent) => void): Promise<UnlistenFn> =>
    listen<JobEvent>("nexusmuxer://job-event", (event) => cb(event.payload)),
  onAnalysisProgress: (cb: (ev: AnalysisProgressEvent) => void): Promise<UnlistenFn> =>
    listen<AnalysisProgressEvent>("nexusmuxer://analysis-progress", (event) => cb(event.payload)),
  onDaemonStatus: (cb: (status: DaemonStatusEvent) => void): Promise<UnlistenFn> =>
    listen<DaemonStatusEvent>("nexusmuxer://daemon-status", (event) => cb(event.payload)),
  onUpdateProgress: (cb: (ev: UpdateProgressEvent) => void): Promise<UnlistenFn> =>
    listen<UpdateProgressEvent>("nexusmuxer://update-progress", (event) => cb(event.payload)),
  onOcrAddonProgress: (cb: (ev: OcrAddonProgressEvent) => void): Promise<UnlistenFn> =>
    listen<OcrAddonProgressEvent>("nexusmuxer://ocr-addon-progress", (event) => cb(event.payload)),
};

export type { ToolchainStatus, HardwareCapabilities };
