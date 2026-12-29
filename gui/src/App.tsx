import React, { Suspense, lazy, useCallback, useEffect, useRef, useState } from "react";
import { open, save } from "@tauri-apps/plugin-dialog";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  CheckCircle2,
  Clipboard,
  Copy,
  FilePlus2,
  GitBranch,
  ListOrdered,
  Plus,
  RefreshCw,
  Scissors,
  X,
} from "lucide-react";
import { ipcApi } from "./api/ipcClient";
import {
  ContextMenu,
  type ContextMenuEntry,
  type ContextMenuState,
} from "./components/ContextMenu";
import { MenuBar } from "./components/MenuBar";
import { MultiplexerView } from "./components/MultiplexerView";
import type { LiveLogEntry, NodeLiveMetrics } from "./components/QueueView";
import { Sidebar } from "./components/Sidebar";
import { StatusBar } from "./components/StatusBar";
import { UpdateModal } from "./components/UpdateModal";

const BatchView = lazy(() =>
  import("./components/BatchView").then((m) => ({ default: m.BatchView }))
);
const InfoToolView = lazy(() =>
  import("./components/InfoToolView").then((m) => ({ default: m.InfoToolView }))
);
const PresetEditorView = lazy(() =>
  import("./components/PresetEditorView").then((m) => ({ default: m.PresetEditorView }))
);
const QueueView = lazy(() =>
  import("./components/QueueView").then((m) => ({ default: m.QueueView }))
);
const SettingsView = lazy(() =>
  import("./components/SettingsView").then((m) => ({ default: m.SettingsView }))
);
const SystemView = lazy(() =>
  import("./components/SystemView").then((m) => ({ default: m.SystemView }))
);
import { useI18n } from "./i18n";
import {
  buildJobSpecFromTab,
  createDemuxSidecarsForTrack,
  normalizeTrackAction,
  type AppMeta,
  type AppNavSection,
  type AutoCropResult,
  type CleanupPolicy,
  type DaemonConnectionInfo,
  type DemuxSidecarRowState,
  type DemuxSidecarSpec,
  type HardwareCapabilities,
  type JobEvent,
  type JobSpec,
  type JobSummary,
  type MediaGraph,
  type MuxTabState,
  type NodeTelemetry,
  type OcrAddonProgressEvent,
  type PresetInfo,
  type MkvHeaderPatchSpec,
  type SourceEntry,
  type ToolchainStatus,
  type TrackAutoNamerConfig,
  type TrackRowState,
  type UpdateReleaseInfo,
  type VisionLlmAddonStatus,
} from "./types/ipc";
import {
  DEFAULT_AUTO_NAMER_CONFIG,
  normalizeAutoNamerConfig,
} from "./utils/autoNamer";
import {
  dirname,
  extractErrorMessage,
  formatJobDisplayName,
  getMaxCpuParallelism,
  getMaxGpuParallelism,
  makeUid,
  recommendedCpuParallelism,
  replaceOutputExtension,
  suggestDemuxTargetDir,
  suggestMuxOutputPath,
} from "./utils/format";

interface ToastItem {
  id: string;
  kind: "info" | "success" | "error";
  text: string;
}

function applyDemuxSidecarsFromSpec(
  rows: TrackRowState[],
  sidecars: DemuxSidecarSpec[],
  legacyExtractRpu: boolean,
  legacyExtractHdr10Plus: boolean
): TrackRowState[] {
  const hasExplicit = sidecars.length > 0;
  let usedLegacyVideo = false;
  return rows.map((row) => {
    const existing = row.demuxSidecars ?? [];
    if (existing.length === 0) return row;
    const isFirstVideo = !usedLegacyVideo && row.track.kind === "video";
    if (isFirstVideo) usedLegacyVideo = true;
    const nextSidecars: DemuxSidecarRowState[] = existing.map((sc) => {
      if (hasExplicit) {
        const matched = sidecars.find((specSc) => {
          if (
            specSc.source_input_index !== row.sourceInputIndex ||
            specSc.source_track_index !== row.track.index
          ) {
            return false;
          }
          if (sc.sidecarType === "dv_rpu") return specSc.kind.sidecar === "dolby_vision_rpu";
          if (sc.sidecarType === "dv_bl") return specSc.kind.sidecar === "dolby_vision_base_layer";
          if (sc.sidecarType === "dv_el") {
            return specSc.kind.sidecar === "dolby_vision_enhancement_layer";
          }
          return specSc.kind.sidecar === "hdr10_plus_json";
        });
        if (!matched) {
          return { ...sc, enabled: false };
        }
        return {
          ...sc,
          enabled: true,
          convertTo81:
            matched.kind.sidecar === "dolby_vision_rpu"
              ? Boolean(matched.kind.convert_to_81)
              : false,
          cropRpu:
            matched.kind.sidecar === "dolby_vision_rpu"
              ? Boolean(matched.kind.crop_rpu)
              : false,
          filenameOverride: matched.filename_override ?? null,
        };
      }
      if (!isFirstVideo) return { ...sc, enabled: false };
      if (sc.sidecarType === "dv_rpu") return { ...sc, enabled: legacyExtractRpu };
      if (sc.sidecarType === "hdr10_plus") return { ...sc, enabled: legacyExtractHdr10Plus };
      return { ...sc, enabled: false };
    });
    return { ...row, demuxSidecars: nextSidecars };
  });
}

function createEmptyMuxTab(
  defaultCpu?: number | null,
  defaultGpu?: number | null,
  hardware?: HardwareCapabilities | null
): MuxTabState {
  const maxCpu = getMaxCpuParallelism(hardware);
  const maxGpu = getMaxGpuParallelism(hardware);
  const initialCpu =
    defaultCpu != null
      ? Math.max(1, Math.min(maxCpu, defaultCpu))
      : recommendedCpuParallelism(hardware);
  const initialGpu =
    defaultGpu != null && maxGpu > 0
      ? Math.max(1, Math.min(maxGpu, defaultGpu))
      : null;
  return {
    id: makeUid("tab"),
    activeSubTab: "workflow",
    sources: [],
    tracks: [],
    selectedSourceUid: null,
    selectedTrackUid: null,
    selectedSidecarUid: null,
    outputMode: "mux",
    outputPath: "",
    demuxDir: "",
    demuxCreateFolder: true,
    demuxPrefix: "",
    targetContainer: "matroska",
    mp4Faststart: false,
    mp4DvMuxer: "mp4_box",
    blurayAsIso: false,
    maxParallelCpu: initialCpu,
    maxParallelGpu: initialGpu,
    parallelCpuCustom: false,
    parallelGpuCustom: false,
    appliedPresetId: null,
    presetDecisions: [],
    presetWarnings: [],
    validationReport: null,
    dagPlan: null,
    runAutoCropOnPlan: false,
    lastUndoSnapshotId: null,
    isBusy: false,
    busyLabel: null,
  };
}

export const App: React.FC = () => {
  const { t, localeMeta } = useI18n();
  const tRef = useRef(t);
  const bcp47Ref = useRef(localeMeta.bcp47);
  tRef.current = t;
  bcp47Ref.current = localeMeta.bcp47;

  const [meta, setMeta] = useState<AppMeta | null>(null);
  const [daemonInfo, setDaemonInfo] = useState<DaemonConnectionInfo | null>(null);
  const [daemonError, setDaemonError] = useState<string | null>(null);
  const [activeNav, setActiveNav] = useState<AppNavSection>("multiplexer");

  const [toolchain, setToolchain] = useState<ToolchainStatus | null>(null);
  const [hardware, setHardware] = useState<HardwareCapabilities | null>(null);
  const [presets, setPresets] = useState<PresetInfo[]>([]);
  const [jobs, setJobs] = useState<JobSummary[]>([]);
  const jobsRef = useRef<JobSummary[]>(jobs);
  jobsRef.current = jobs;
  const [logs, setLogs] = useState<LiveLogEntry[]>([]);
  const [nodeMetrics, setNodeMetrics] = useState<Record<string, NodeLiveMetrics>>({});
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  const [tabs, setTabs] = useState<MuxTabState[]>(() => [createEmptyMuxTab()]);
  const tabsRef = useRef<MuxTabState[]>(tabs);
  tabsRef.current = tabs;
  const [activeTabId, setActiveTabId] = useState<string>(() => "");
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [pendingInfoPath, setPendingInfoPath] = useState<string | null>(null);
  const [infoMounted, setInfoMounted] = useState(false);

  const [settingsLoaded, setSettingsLoaded] = useState(false);
  const [autoCheckUpdates, setAutoCheckUpdates] = useState(true);
  const [cleanupPolicy, setCleanupPolicy] = useState<CleanupPolicy>("always_delete");
  const cleanupPolicyRef = useRef<CleanupPolicy>("always_delete");
  cleanupPolicyRef.current = cleanupPolicy;
  const [scratchDir, setScratchDir] = useState("");
  const scratchDirRef = useRef("");
  scratchDirRef.current = scratchDir;
  const [defaultParallelCpu, setDefaultParallelCpu] = useState<number | null>(null);
  const defaultParallelCpuRef = useRef<number | null>(null);
  defaultParallelCpuRef.current = defaultParallelCpu;
  const [defaultParallelGpu, setDefaultParallelGpu] = useState<number | null>(null);
  const defaultParallelGpuRef = useRef<number | null>(null);
  defaultParallelGpuRef.current = defaultParallelGpu;
  const hardwareRef = useRef<HardwareCapabilities | null>(null);
  hardwareRef.current = hardware;
  const [autoNamerConfig, setAutoNamerConfig] = useState<Required<TrackAutoNamerConfig>>(
    DEFAULT_AUTO_NAMER_CONFIG
  );
  const [skippedUpdateVersion, setSkippedUpdateVersion] = useState<string | null>(null);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [availableUpdate, setAvailableUpdate] = useState<UpdateReleaseInfo | null>(null);
  const [updateModalOpen, setUpdateModalOpen] = useState(false);
  const [lastUpdateStatus, setLastUpdateStatus] = useState<string | null>(null);
  const checkingUpdatesRef = useRef(false);
  const [visionLlmStatus, setVisionLlmStatus] = useState<VisionLlmAddonStatus | null>(null);
  const [visionLlmInstalling, setVisionLlmInstalling] = useState(false);
  const [visionLlmProgress, setVisionLlmProgress] = useState<OcrAddonProgressEvent | null>(null);

  useEffect(() => {
    if (activeNav === "info") {
      setInfoMounted(true);
    }
  }, [activeNav]);

  const clearPendingInfoPath = useCallback(() => setPendingInfoPath(null), []);

  const effectiveTabId = tabs.some((t) => t.id === activeTabId)
    ? activeTabId
    : tabs[0]?.id ?? "";
  const effectiveTabIdRef = useRef<string>(effectiveTabId);
  effectiveTabIdRef.current = effectiveTabId;

  const notify = useCallback((kind: ToastItem["kind"], text: string) => {
    const id = makeUid("toast");
    setToasts((prev) => {
      if (kind === "error") {
        return [...prev, { id, kind, text }];
      }
      const next: ToastItem[] = [...prev, { id, kind, text }];
      let transientCount = next.filter((item) => item.kind !== "error").length;
      if (transientCount <= 4) {
        return next;
      }
      const result: ToastItem[] = [];
      for (const item of next) {
        if (item.kind !== "error" && transientCount > 4) {
          transientCount -= 1;
          continue;
        }
        result.push(item);
      }
      return result;
    });
    if (kind !== "error") {
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((item) => item.id !== id));
      }, 5500);
    }
  }, []);

  const refreshSystemAndData = useCallback(async (forceHardwareRefresh = false) => {
    const hwPromise = forceHardwareRefresh
      ? ipcApi.refreshHardware()
      : ipcApi.getHardware();

    // Update each slice immediately as it settles so a cold GPU probe never blocks
    // presets, job queue, or toolchain diagnostics.
    const tasks: Array<Promise<unknown>> = [
      ipcApi.getToolchain().then((tc) => setToolchain(tc)),
      hwPromise.then((hw) => setHardware(hw)),
      ipcApi.listPresets().then((pr) => setPresets(pr)),
      ipcApi.listJobs().then((jb) => setJobs(jb)),
    ];
    const results = await Promise.allSettled(tasks);
    const firstRejected = results.find(
      (r): r is PromiseRejectedResult => r.status === "rejected"
    );
    if (firstRejected) {
      throw firstRejected.reason;
    }
  }, []);

  const refreshJobs = useCallback(async () => {
    try {
      const list = await ipcApi.listJobs();
      setJobs((prev) => {
        const prevById = new Map(prev.map((j) => [j.job_id, j]));
        return list.map((remote) => {
          const local = prevById.get(remote.job_id);
          if (local && remote.status === "running" && local.status === "running") {
            return {
              ...remote,
              progress_percent: Math.max(remote.progress_percent, local.progress_percent),
              started_at_unix_ms: remote.started_at_unix_ms ?? local.started_at_unix_ms ?? null,
              eta_seconds: remote.eta_seconds ?? local.eta_seconds ?? null,
              throughput_mb_s: remote.throughput_mb_s ?? local.throughput_mb_s ?? null,
              active_node_percent: remote.active_node_percent ?? local.active_node_percent ?? null,
              telemetry: remote.telemetry ?? local.telemetry ?? null,
            };
          }
          return remote;
        });
      });
    } catch {
      // Ignore transient errors
    }
  }, []);

  const refreshPresets = useCallback(async () => {
    try {
      const list = await ipcApi.listPresets();
      setPresets(list);
    } catch (err) {
      notify("error", extractErrorMessage(err));
    }
  }, [notify]);

  const refreshVisionLlmStatus = useCallback(async () => {
    try {
      const st = await ipcApi.getVisionLlmAddonStatus();
      setVisionLlmStatus(st);
    } catch {
      // Ignore if Tauri command is unavailable during hot-reload
    }
  }, []);

  const handleInstallVisionLlm = useCallback(async () => {
    if (visionLlmInstalling) return;
    setVisionLlmInstalling(true);
    setVisionLlmProgress({
      stage: "downloading",
      current_file: "llama-b13791-bin-win-vulkan-x64.zip",
      downloaded_bytes: 0,
      total_bytes: 1_466_060_649,
      percent: 0,
    });
    try {
      const st = await ipcApi.installVisionLlmAddon();
      setVisionLlmStatus(st);
      notify("success", tRef.current("ocrAddon.installedNotice"));
    } catch (err) {
      const msg = extractErrorMessage(err);
      if (!msg.toLowerCase().includes("cancel")) {
        notify("error", msg);
      }
    } finally {
      setVisionLlmInstalling(false);
      await refreshVisionLlmStatus();
    }
  }, [notify, refreshVisionLlmStatus, visionLlmInstalling]);

  const handleCancelVisionLlmInstall = useCallback(async () => {
    try {
      await ipcApi.cancelVisionLlmAddonInstall();
    } catch {
      // Ignore
    }
  }, []);

  const handleUninstallVisionLlm = useCallback(async () => {
    try {
      const st = await ipcApi.uninstallVisionLlmAddon();
      setVisionLlmStatus(st);
      setVisionLlmProgress(null);
      notify("info", tRef.current("ocrAddon.uninstalledNotice"));
    } catch (err) {
      notify("error", extractErrorMessage(err));
    }
  }, [notify]);

  useEffect(() => {
    void refreshVisionLlmStatus();
    let unlisten: (() => void) | undefined;
    void ipcApi
      .onOcrAddonProgress((ev) => {
        setVisionLlmProgress(ev);
      })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, [refreshVisionLlmStatus]);

  const connectAndBootstrap = useCallback(async () => {
    try {
      const info = await ipcApi.connectDaemon();
      setDaemonInfo(info);
      setDaemonError(null);
      await refreshSystemAndData();
    } catch (err) {
      const msg = extractErrorMessage(err, tRef.current("common.unexpectedError"));
      setDaemonError(msg);
      notify("error", tRef.current("app.daemonUnreachable", { msg }));
    }
  }, [notify, refreshSystemAndData]);

  const handleReconnect = useCallback(async () => {
    try {
      const info = await ipcApi.reconnectDaemon();
      setDaemonInfo(info);
      setDaemonError(null);
      await refreshSystemAndData();
      notify("success", tRef.current("app.daemonReconnected"));
    } catch (err) {
      const msg = extractErrorMessage(err, tRef.current("common.unexpectedError"));
      setDaemonError(msg);
      notify("error", msg);
    }
  }, [notify, refreshSystemAndData]);

  useEffect(() => {
    void ipcApi.getAppMeta().then(setMeta).catch(() => {});
    void ipcApi
      .getAppSettings()
      .then((s) => {
        setAutoCheckUpdates(Boolean(s.auto_check_updates));
        const policy: CleanupPolicy =
          s.cleanup_policy === "always_delete" ||
          s.cleanup_policy === "delete_on_success_keep_on_error" ||
          s.cleanup_policy === "keep_all_intermediates"
            ? s.cleanup_policy
            : s.clean_temp_on_failure !== false
              ? "always_delete"
              : "delete_on_success_keep_on_error";
        setCleanupPolicy(policy);
        cleanupPolicyRef.current = policy;
        const dir = s.scratch_dir ?? "";
        setScratchDir(dir);
        scratchDirRef.current = dir;
        const savedCpu =
          s.default_parallel_cpu != null && s.default_parallel_cpu >= 1
            ? s.default_parallel_cpu
            : null;
        const savedGpu =
          s.default_parallel_gpu != null && s.default_parallel_gpu >= 1
            ? s.default_parallel_gpu
            : null;
        setDefaultParallelCpu(savedCpu);
        defaultParallelCpuRef.current = savedCpu;
        setDefaultParallelGpu(savedGpu);
        defaultParallelGpuRef.current = savedGpu;
        if (s.auto_namer) {
          setAutoNamerConfig(normalizeAutoNamerConfig(s.auto_namer));
        }
        setSkippedUpdateVersion(s.skipped_update_version ?? null);
      })
      .catch(() => {
        // Default to enabled if settings cannot be read yet; backend still gates strictly.
      })
      .finally(() => {
        setSettingsLoaded(true);
      });
    void connectAndBootstrap();
  }, [connectAndBootstrap]);

  const runUpdateCheck = useCallback(
    async (manual: boolean) => {
      if (checkingUpdatesRef.current) return;
      checkingUpdatesRef.current = true;
      setCheckingUpdates(true);
      try {
        const res = await ipcApi.checkForUpdates(manual);
        if (res.status === "disabled") {
          setLastUpdateStatus(tRef.current("settings.updates.statusDisabled"));
          return;
        }
        if (res.status === "update_available" && res.release) {
          setAvailableUpdate(res.release);
          setLastUpdateStatus(
            tRef.current("settings.updates.statusAvailable", {
              version: res.release.version,
            })
          );
          if (manual || !res.skipped) {
            setUpdateModalOpen(true);
          }
        } else {
          setAvailableUpdate(null);
          setLastUpdateStatus(
            tRef.current("settings.updates.statusUpToDate", {
              version: res.current_version,
            })
          );
          if (manual) {
            notify(
              "success",
              tRef.current("update.upToDateNotice", {
                version: res.current_version,
              })
            );
          }
        }
      } catch (err) {
        if (manual) {
          const msg = extractErrorMessage(err, tRef.current("common.unexpectedError"));
          setLastUpdateStatus(tRef.current("settings.updates.statusError"));
          notify("error", tRef.current("update.checkFailedNotice", { error: msg }));
        }
      } finally {
        checkingUpdatesRef.current = false;
        setCheckingUpdates(false);
      }
    },
    [notify]
  );

  useEffect(() => {
    if (!settingsLoaded || !autoCheckUpdates) {
      return;
    }
    const initialTimer = window.setTimeout(() => {
      void runUpdateCheck(false);
    }, 4000);
    const intervalId = window.setInterval(() => {
      void runUpdateCheck(false);
    }, 6 * 60 * 60 * 1000);
    return () => {
      window.clearTimeout(initialTimer);
      window.clearInterval(intervalId);
    };
  }, [settingsLoaded, autoCheckUpdates, runUpdateCheck]);

  const handleToggleAutoCheckUpdates = useCallback(
    async (enabled: boolean) => {
      try {
        const saved = await ipcApi.saveAppSettings({ auto_check_updates: enabled });
        setAutoCheckUpdates(Boolean(saved.auto_check_updates));
        if (!enabled) {
          setLastUpdateStatus(tRef.current("settings.updates.statusDisabled"));
          notify("info", tRef.current("settings.updates.disabledNotice"));
        } else {
          setLastUpdateStatus(null);
          notify("success", tRef.current("settings.updates.enabledNotice"));
        }
      } catch (err) {
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify]
  );

  const handleChangeCleanupPolicy = useCallback(
    async (policy: CleanupPolicy) => {
      try {
        const saved = await ipcApi.saveAppSettings({ cleanup_policy: policy });
        const nextPolicy: CleanupPolicy = saved.cleanup_policy ?? policy;
        setCleanupPolicy(nextPolicy);
        cleanupPolicyRef.current = nextPolicy;
        const label =
          nextPolicy === "always_delete"
            ? tRef.current("mux.cleanup.alwaysDelete")
            : nextPolicy === "delete_on_success_keep_on_error"
              ? tRef.current("mux.cleanup.deleteOnSuccess")
              : tRef.current("mux.cleanup.keepAll");
        notify(
          "success",
          tRef.current("settings.temp.policySavedNotice", { policy: label })
        );
      } catch (err) {
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify]
  );

  const handleChangeScratchDir = useCallback(
    async (dir: string) => {
      setScratchDir(dir);
      scratchDirRef.current = dir;
      try {
        await ipcApi.saveAppSettings({ scratch_dir: dir.trim() });
      } catch (err) {
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify]
  );

  const handleSkipUpdateVersion = useCallback(
    async (version: string) => {
      try {
        const saved = await ipcApi.saveAppSettings({ skipped_update_version: version });
        setSkippedUpdateVersion(saved.skipped_update_version ?? null);
        setUpdateModalOpen(false);
        notify("info", tRef.current("update.skippedNotice", { version }));
      } catch (err) {
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify]
  );

  const handleClearSkippedVersion = useCallback(async () => {
    try {
      const saved = await ipcApi.saveAppSettings({ skipped_update_version: "" });
      setSkippedUpdateVersion(saved.skipped_update_version ?? null);
      notify("info", tRef.current("settings.updates.skippedClearedNotice"));
    } catch (err) {
      notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
    }
  }, [notify]);

  // Windows taskbar progress bar integration (like gMKVExtractGUI).
  const lastTaskbarStateRef = useRef<{ status: string; progress: number | null }>({
    status: "none",
    progress: null,
  });
  useEffect(() => {
    const running = jobs.filter((j) => j.status === "running");
    let nextStatus: "none" | "normal" | "indeterminate" = "none";
    let nextProgress: number | null = null;

    if (running.length > 0) {
      const avg = Math.round(
        running.reduce((sum, j) => sum + Math.max(0, Math.min(100, j.progress_percent)), 0) /
          running.length
      );
      const anyCompleted = running.some((j) => j.completed_nodes > 0);
      if (avg <= 0 && !anyCompleted) {
        nextStatus = "indeterminate";
        nextProgress = null;
      } else {
        nextStatus = "normal";
        nextProgress = Math.max(1, Math.min(100, avg));
      }
    } else if (jobs.some((j) => j.status === "queued")) {
      nextStatus = "indeterminate";
      nextProgress = null;
    }

    const prev = lastTaskbarStateRef.current;
    if (prev.status !== nextStatus || prev.progress !== nextProgress) {
      lastTaskbarStateRef.current = { status: nextStatus, progress: nextProgress };
      void ipcApi.setTaskbarProgress(nextStatus, nextProgress ?? undefined).catch(() => {});
    }
  }, [jobs]);

  useEffect(() => {
    return () => {
      void ipcApi.setTaskbarProgress("none").catch(() => {});
    };
  }, []);

  interface JobProgressTracker {
    nodePercents: Record<string, number>;
    activeEtas: Record<string, number>;
    completedIds: Set<string>;
    startedAtMs: number;
    lastNodeId?: string;
    lastLabel?: string;
    lastNodePercent?: number | null;
    throughputMbS?: number | null;
    telemetry?: NodeTelemetry | null;
    fpsHistory: number[];
    throughputHistory: number[];
  }

  const computeLinearJobMetrics = (
    tracker: JobProgressTracker,
    totalNodes: number,
    prevProgress: number
  ): { progress: number; etaSeconds: number | null } => {
    if (totalNodes <= 0) {
      const activeVals = Object.values(tracker.nodePercents);
      const raw = activeVals.length > 0 ? Math.max(...activeVals) : 0;
      const progress = Math.max(prevProgress, Math.min(99.9, raw));
      const etaVals = Object.values(tracker.activeEtas);
      const maxEta = etaVals.length > 0 ? Math.max(...etaVals) : null;
      return { progress, etaSeconds: maxEta };
    }

    let sum = 0;
    for (const val of Object.values(tracker.nodePercents)) {
      sum += val;
    }
    const raw = Math.max(0, Math.min(99.9, sum / totalNodes));
    const progress = Math.max(prevProgress, raw);

    const etaVals = Object.values(tracker.activeEtas);
    const maxActiveEta = etaVals.length > 0 ? Math.max(...etaVals) : null;
    const activeCount = Math.max(0, Object.keys(tracker.nodePercents).length - tracker.completedIds.size);
    const futureNodes = Math.max(0, totalNodes - tracker.completedIds.size - activeCount);

    let etaSeconds: number | null = maxActiveEta;
    if (futureNodes > 0) {
      const elapsedSec = (Date.now() - tracker.startedAtMs) / 1000;
      if (progress >= 1.5 && elapsedSec >= 2) {
        const globalEta = Math.round((elapsedSec * (100 - progress)) / progress);
        etaSeconds = Math.max(maxActiveEta ?? 0, globalEta);
      }
    }
    return { progress, etaSeconds };
  };

  const jobProgressTrackerRef = useRef<Record<string, JobProgressTracker>>({});
  const dirtyJobIdsRef = useRef<Set<string>>(new Set());
  const pendingLogsRef = useRef<LiveLogEntry[]>([]);
  const flushTimerRef = useRef<number | null>(null);

  const flushBatchedEvents = useCallback(() => {
    if (flushTimerRef.current !== null) {
      window.clearTimeout(flushTimerRef.current);
      flushTimerRef.current = null;
    }

    if (dirtyJobIdsRef.current.size > 0) {
      const dirtyIds = Array.from(dirtyJobIdsRef.current);
      dirtyJobIdsRef.current.clear();

      setJobs((prevJobs) => {
        const computedByJob: Record<string, { progress: number; etaSeconds: number | null; tracker: JobProgressTracker }> = {};
        const nextJobs = prevJobs.map((j) => {
          if (!dirtyIds.includes(j.job_id)) return j;
          const tracker = jobProgressTrackerRef.current[j.job_id];
          if (!tracker) return j;
          const { progress, etaSeconds } = computeLinearJobMetrics(
            tracker,
            j.total_nodes,
            j.progress_percent
          );
          computedByJob[j.job_id] = { progress, etaSeconds, tracker };
          return {
            ...j,
            status: "running" as const,
            progress_percent: progress,
            completed_nodes: Math.max(j.completed_nodes, tracker.completedIds.size),
            eta_seconds: etaSeconds,
            throughput_mb_s: tracker.throughputMbS ?? j.throughput_mb_s ?? null,
            active_node_percent: tracker.lastNodePercent ?? j.active_node_percent ?? null,
            telemetry: tracker.telemetry ?? j.telemetry ?? null,
          };
        });

        setNodeMetrics((prevMetrics) => {
          const next = { ...prevMetrics };
          for (const jobId of dirtyIds) {
            const tracker = jobProgressTrackerRef.current[jobId];
            if (!tracker) continue;
            const comp = computedByJob[jobId];
            next[jobId] = {
              ...next[jobId],
              nodeId: tracker.lastNodeId ?? next[jobId]?.nodeId ?? "",
              label: tracker.lastLabel ?? next[jobId]?.label,
              nodePercent: tracker.lastNodePercent ?? next[jobId]?.nodePercent ?? null,
              throughputMbS: tracker.throughputMbS ?? next[jobId]?.throughputMbS ?? null,
              etaSeconds: comp ? comp.etaSeconds : next[jobId]?.etaSeconds ?? null,
              telemetry: tracker.telemetry ?? next[jobId]?.telemetry ?? null,
              fpsHistory: [...tracker.fpsHistory],
              throughputHistory: [...tracker.throughputHistory],
            };
          }
          return next;
        });

        return nextJobs;
      });
    }

    if (pendingLogsRef.current.length > 0) {
      const batch = pendingLogsRef.current;
      pendingLogsRef.current = [];
      setLogs((prev) => [...prev, ...batch].slice(-800));
    }
  }, []);

  const scheduleBatchedFlush = useCallback(() => {
    if (flushTimerRef.current !== null) return;
    flushTimerRef.current = window.setTimeout(() => {
      flushBatchedEvents();
    }, 150);
  }, [flushBatchedEvents]);

  useEffect(() => {
    let unlistenEvents: (() => void) | undefined;
    let unlistenStatus: (() => void) | undefined;

    const getOrCreateTracker = (jobId: string): JobProgressTracker => {
      let tr = jobProgressTrackerRef.current[jobId];
      if (!tr) {
        tr = {
          nodePercents: {},
          activeEtas: {},
          completedIds: new Set<string>(),
          startedAtMs: Date.now(),
          fpsHistory: [],
          throughputHistory: [],
        };
        jobProgressTrackerRef.current[jobId] = tr;
      }
      return tr;
    };

    const handleJobEvent = (ev: JobEvent) => {
      const now = new Date().toLocaleTimeString(bcp47Ref.current);
      switch (ev.event) {
        case "job_started": {
          flushBatchedEvents();
          const startedNowMs = Date.now();
          jobProgressTrackerRef.current[ev.job_id] = {
            nodePercents: {},
            activeEtas: {},
            completedIds: new Set<string>(),
            startedAtMs: startedNowMs,
            fpsHistory: [],
            throughputHistory: [],
          };
          setJobs((prev) =>
            prev.map((j) =>
              j.job_id === ev.job_id
                ? {
                    ...j,
                    status: "running",
                    total_nodes: ev.total_nodes,
                    completed_nodes: 0,
                    progress_percent: 0,
                    started_at_unix_ms: j.started_at_unix_ms ?? startedNowMs,
                    elapsed_ms: null,
                    eta_seconds: null,
                    throughput_mb_s: null,
                    active_node_percent: 0,
                    telemetry: null,
                  }
                : j
            )
          );
          void refreshJobs();
          break;
        }
        case "node_started": {
          flushBatchedEvents();
          const tr = getOrCreateTracker(ev.job_id);
          tr.lastNodeId = ev.node_id;
          tr.lastLabel = ev.label;
          tr.lastNodePercent = 0;
          tr.telemetry = null;
          tr.fpsHistory = [];
          tr.throughputHistory = [];
          if (tr.nodePercents[ev.node_id] == null) {
            tr.nodePercents[ev.node_id] = 0;
          }
          setNodeMetrics((prev) => ({
            ...prev,
            [ev.job_id]: {
              ...prev[ev.job_id],
              nodeId: ev.node_id,
              label: ev.label,
              nodePercent: 0,
              telemetry: null,
              fpsHistory: [],
              throughputHistory: [],
            },
          }));
          setJobs((prev) =>
            prev.map((j) =>
              j.job_id === ev.job_id
                ? {
                    ...j,
                    status: "running",
                    current_node: ev.label,
                    active_node_percent: 0,
                    telemetry: null,
                  }
                : j
            )
          );
          break;
        }
        case "node_progress": {
          const tr = getOrCreateTracker(ev.job_id);
          if (!tr.completedIds.has(ev.node_id)) {
            const clamped = Math.max(0, Math.min(100, ev.percent));
            const prevPct = tr.nodePercents[ev.node_id] ?? 0;
            tr.nodePercents[ev.node_id] = Math.max(prevPct, clamped);
            tr.lastNodeId = ev.node_id;
            tr.lastNodePercent = clamped;
            if (ev.eta_seconds != null) {
              tr.activeEtas[ev.node_id] = ev.eta_seconds;
            }
            if (ev.throughput_mb_s != null) {
              tr.throughputMbS = ev.throughput_mb_s;
              if (ev.throughput_mb_s > 0 && Number.isFinite(ev.throughput_mb_s)) {
                tr.throughputHistory.push(ev.throughput_mb_s);
                if (tr.throughputHistory.length > 40) tr.throughputHistory.shift();
              }
            }
            if (ev.telemetry) {
              tr.telemetry = ev.telemetry;
              if (ev.telemetry.fps != null && ev.telemetry.fps > 0 && Number.isFinite(ev.telemetry.fps)) {
                tr.fpsHistory.push(ev.telemetry.fps);
                if (tr.fpsHistory.length > 40) tr.fpsHistory.shift();
              }
            }
            dirtyJobIdsRef.current.add(ev.job_id);
            scheduleBatchedFlush();
          }
          break;
        }
        case "node_completed": {
          flushBatchedEvents();
          const tr = getOrCreateTracker(ev.job_id);
          tr.completedIds.add(ev.node_id);
          tr.nodePercents[ev.node_id] = 100;
          delete tr.activeEtas[ev.node_id];
          setJobs((prev) =>
            prev.map((j) => {
              if (j.job_id !== ev.job_id) return j;
              const { progress, etaSeconds } = computeLinearJobMetrics(
                tr,
                j.total_nodes,
                j.progress_percent
              );
              setNodeMetrics((pm) => ({
                ...pm,
                [ev.job_id]: {
                  ...pm[ev.job_id],
                  nodeId: pm[ev.job_id]?.nodeId ?? ev.node_id,
                  etaSeconds,
                },
              }));
              return {
                ...j,
                completed_nodes: Math.min(j.total_nodes, tr.completedIds.size),
                progress_percent: progress,
                eta_seconds: etaSeconds,
              };
            })
          );
          break;
        }
        case "log_line":
          pendingLogsRef.current.push({
            id: makeUid("log"),
            jobId: ev.job_id,
            nodeId: ev.node_id,
            level: ev.level,
            message: ev.message,
            time: now,
          });
          scheduleBatchedFlush();
          break;
        case "job_finished":
          flushBatchedEvents();
          delete jobProgressTrackerRef.current[ev.job_id];
          dirtyJobIdsRef.current.delete(ev.job_id);
          setJobs((prev) =>
            prev.map((j) =>
              j.job_id === ev.job_id
                ? {
                    ...j,
                    status: ev.status,
                    output_path: ev.output_path ?? j.output_path,
                    error: ev.error ?? j.error,
                    progress_percent: ev.status === "succeeded" ? 100 : j.progress_percent,
                    current_node: null,
                    finished_at_unix_ms: Date.now(),
                    elapsed_ms: ev.elapsed_ms,
                    eta_seconds: null,
                    throughput_mb_s: null,
                    active_node_percent: null,
                    telemetry: null,
                  }
                : j
            )
          );
          const existingJob = jobsRef.current.find((j) => j.job_id === ev.job_id);
          const finishedJobLabel = formatJobDisplayName(
            ev.output_path ?? existingJob?.output_path,
            ev.job_id,
            existingJob?.display_name
          );
          if (ev.status === "succeeded") {
            notify("success", tRef.current("app.jobSucceeded", { jobId: finishedJobLabel }));
          } else if (ev.status === "failed") {
            notify(
              "error",
              tRef.current("app.jobFailed", {
                jobId: finishedJobLabel,
                error: ev.error ?? tRef.current("common.unexpectedError"),
              })
            );
          }
          void refreshJobs();
          break;
      }
    };

    ipcApi
      .onJobEvent(handleJobEvent)
      .then((fn) => {
        unlistenEvents = fn;
      })
      .catch(() => {});

    ipcApi
      .onDaemonStatus((st) => {
        setDaemonInfo((prev) =>
          prev ? { ...prev, connected: st.connected } : prev
        );
        if (!st.connected && st.message) {
          setDaemonError(st.message);
        }
      })
      .then((fn) => {
        unlistenStatus = fn;
      })
      .catch(() => {});

    return () => {
      if (flushTimerRef.current !== null) {
        window.clearTimeout(flushTimerRef.current);
      }
      if (unlistenEvents) unlistenEvents();
      if (unlistenStatus) unlistenStatus();
    };
  }, [flushBatchedEvents, notify, refreshJobs, scheduleBatchedFlush]);

  const updateTab = useCallback(
    (tabId: string, updater: (tab: MuxTabState) => MuxTabState) => {
      setTabs((prev) => prev.map((t) => (t.id === tabId ? updater(t) : t)));
    },
    []
  );

  const resolveTabOutputPath = useCallback(
    async (tabId: string, candidatePath: string, isDirectory = false) => {
      const trimmed = candidatePath.trim();
      if (!trimmed) return;
      try {
        const res = await ipcApi.resolveOutputPath(trimmed, isDirectory);
        if (res.renamed && res.resolved_path !== trimmed) {
          updateTab(tabId, (tabItem) =>
            tabItem.outputPath.trim() === trimmed
              ? { ...tabItem, outputPath: res.resolved_path }
              : tabItem
          );
        }
      } catch {
        // Leave the candidate unchanged if daemon is temporarily unavailable
      }
    },
    [updateTab]
  );

  const handleNewTab = useCallback(() => {
    const t = createEmptyMuxTab(
      defaultParallelCpuRef.current,
      defaultParallelGpuRef.current,
      hardwareRef.current
    );
    setTabs((prev) => [...prev, t]);
    setActiveTabId(t.id);
    setActiveNav("multiplexer");
  }, []);

  const handleCloseTab = useCallback((id: string) => {
    const current = tabsRef.current;
    const idx = current.findIndex((t) => t.id === id);
    if (idx < 0) return;

    if (current.length <= 1) {
      const fresh = createEmptyMuxTab(
        defaultParallelCpuRef.current,
        defaultParallelGpuRef.current,
        hardwareRef.current
      );
      tabsRef.current = [fresh];
      setTabs([fresh]);
      setActiveTabId(fresh.id);
      return;
    }

    const next = current.filter((t) => t.id !== id);
    tabsRef.current = next;
    setTabs(next);
    if (effectiveTabIdRef.current === id) {
      const fallback = next[Math.max(0, idx - 1)] ?? next[0];
      setActiveTabId(fallback.id);
    }
  }, []);

  const addFilesToTab = useCallback(
    async (tabId: string, paths: string[]) => {
      const unique = Array.from(new Set(paths.filter((p) => p.trim().length > 0)));
      if (unique.length === 0) return;

      updateTab(tabId, (tabItem) => ({
        ...tabItem,
        isBusy: true,
        busyLabel: tRef.current("app.analyzingFiles", { count: unique.length }),
      }));

      try {
        const probed: Array<{ path: string; graph: MediaGraph }> = [];
        const CHUNK_SIZE = 4;
        for (let i = 0; i < unique.length; i += CHUNK_SIZE) {
          const slice = unique.slice(i, i + CHUNK_SIZE);
          const batch = await Promise.all(
            slice.map(async (p) => ({ path: p, graph: await ipcApi.probe(p) }))
          );
          probed.push(...batch);
        }

        const tabBefore = tabsRef.current.find((item) => item.id === tabId);
        let preResolvedSuggestedOutput = "";
        if (tabBefore && !tabBefore.outputPath.trim() && probed.length > 0) {
          const firstCandidatePath = tabBefore.sources[0]?.path ?? probed[0].path;
          const candidate = suggestMuxOutputPath(firstCandidatePath, tabBefore.targetContainer);
          preResolvedSuggestedOutput = candidate;
          try {
            const resolved = await ipcApi.resolveOutputPath(candidate, false);
            preResolvedSuggestedOutput = resolved.resolved_path;
          } catch {
            // Fall back to raw suggestion if daemon is temporarily unavailable
          }
        }

        updateTab(tabId, (t) => {
          const existingPaths = new Set(t.sources.map((s) => s.path.toLowerCase()));
          const nextSources: SourceEntry[] = [...t.sources];
          const nextTracks: TrackRowState[] = [...t.tracks];

          for (const item of probed) {
            if (existingPaths.has(item.path.toLowerCase())) continue;
            existingPaths.add(item.path.toLowerCase());

            const sourceUid = makeUid("src");
            const sourceInputIndex = nextSources.length;
            nextSources.push({
              uid: sourceUid,
              path: item.path,
              graph: item.graph,
            });

            for (const tr of item.graph.tracks) {
              const rowUid = makeUid("trk");
              nextTracks.push({
                uid: rowUid,
                sourceUid,
                sourceInputIndex,
                track: tr,
                lastActiveAction: { op: "copy" },
                demuxSidecars: createDemuxSidecarsForTrack(tr, makeUid),
                operation: {
                  source_input_index: sourceInputIndex,
                  source_track_index: tr.index,
                  action: { op: "copy" },
                  override_language: null,
                  override_title: null,
                  set_default: null,
                  set_forced: null,
                  set_flags: {},
                  delay_ms_override: null,
                  frame_rate_override: null,
                  demux_filename_override: null,
                },
              });
            }
          }

          const firstInput = nextSources[0]?.path;
          const nextOutputPath =
            t.outputPath.trim() ||
            preResolvedSuggestedOutput ||
            (firstInput ? suggestMuxOutputPath(firstInput, t.targetContainer) : "");
          const nextDemuxDir =
            t.demuxDir.trim() ||
            (firstInput ? suggestDemuxTargetDir(firstInput, t.demuxCreateFolder) : "");

          return {
            ...t,
            sources: nextSources,
            tracks: nextTracks,
            selectedSourceUid: t.selectedSourceUid ?? nextSources[0]?.uid ?? null,
            selectedTrackUid: t.selectedTrackUid ?? nextTracks[0]?.uid ?? null,
            outputPath: nextOutputPath,
            demuxDir: nextDemuxDir,
            validationReport: null,
            dagPlan: null,
            isBusy: false,
            busyLabel: null,
          };
        });
      } catch (err) {
        updateTab(tabId, (t) => ({ ...t, isBusy: false, busyLabel: null }));
        notify("error", extractErrorMessage(err));
      }
    },
    [notify, updateTab]
  );

  const applyPresetToTab = useCallback(
    async (tabId: string, presetId: string, preferredLanguages: string[]) => {
      const current = tabs.find((tItem) => tItem.id === tabId);
      if (!current || current.sources.length === 0) {
        notify("error", tRef.current("app.addSourceBeforePreset"));
        return;
      }

      const presetMeta = presets.find((p) => p.id === presetId);
      const targetOut =
        presetMeta?.is_demux
          ? current.demuxDir.trim() ||
            suggestDemuxTargetDir(current.sources[0].path, current.demuxCreateFolder)
          : current.outputPath.trim() ||
            suggestMuxOutputPath(current.sources[0].path, current.targetContainer);

      updateTab(tabId, (tItem) => ({
        ...tItem,
        isBusy: true,
        busyLabel: tRef.current("app.applyingPreset", { presetId }),
      }));

      try {
        const res = await ipcApi.applyPreset({
          preset_id: presetId,
          inputs: current.sources.map((s) => s.path),
          output_path: targetOut,
          preferred_languages: preferredLanguages.length > 0 ? preferredLanguages : ["eng"],
          scratch_dir: scratchDirRef.current.trim() ? scratchDirRef.current.trim() : null,
          cleanup_policy: cleanupPolicyRef.current,
        });

        updateTab(tabId, (t) => {
          const spec = res.job_spec;
          const trackByKey = new Map<string, TrackRowState>();
          t.tracks.forEach((row) => {
            trackByKey.set(`${row.sourceInputIndex}:${row.track.index}`, row);
          });

          const updatedTracks: TrackRowState[] = [];
          for (const op of spec.track_ops) {
            const existing = trackByKey.get(`${op.source_input_index}:${op.source_track_index}`);
            if (!existing) continue;
            const normAction = normalizeTrackAction(op.action);
            updatedTracks.push({
              ...existing,
              lastActiveAction:
                normAction.op !== "drop" ? normAction : existing.lastActiveAction,
              operation: {
                ...op,
                action: normAction,
              },
            });
          }

          // Preserve any tracks not included in track_ops as dropped
          for (const row of t.tracks) {
            if (
              !updatedTracks.some(
                (u) =>
                  u.sourceInputIndex === row.sourceInputIndex &&
                  u.track.index === row.track.index
              )
            ) {
              updatedTracks.push({
                ...row,
                operation: { ...row.operation, action: { op: "drop" } },
              });
            }
          }

          let nextState: MuxTabState = {
            ...t,
            tracks: updatedTracks,
            appliedPresetId: res.preset_id,
            presetDecisions: res.decisions,
            presetWarnings: res.warnings,
            validationReport: null,
            dagPlan: null,
            isBusy: false,
            busyLabel: null,
          };

          if (spec.output.mode === "mux") {
            const resolvedOut = spec.output.output_path.trim()
              ? replaceOutputExtension(spec.output.output_path, spec.output.target_container)
              : t.sources[0]
                ? suggestMuxOutputPath(t.sources[0].path, spec.output.target_container)
                : "";
            nextState = {
              ...nextState,
              outputMode: "mux",
              outputPath: resolvedOut,
              targetContainer: spec.output.target_container,
              mp4Faststart: Boolean(spec.output.mp4_faststart),
              mp4DvMuxer: spec.output.mp4_dv_muxer ?? "mp4_box",
            };
          } else if (spec.output.mode === "demux") {
            const srcDir = t.sources[0]
              ? dirname(t.sources[0].path).replace(/[\\/]+$/, "").toLowerCase()
              : "";
            const outDirNorm = spec.output.output_dir.replace(/[\\/]+$/, "").toLowerCase();
            const syncedTracks = applyDemuxSidecarsFromSpec(
              updatedTracks,
              spec.output.sidecars ?? [],
              Boolean(spec.output.extract_rpu),
              Boolean(spec.output.extract_hdr10_plus)
            );
            nextState = {
              ...nextState,
              tracks: syncedTracks,
              outputMode: "demux",
              selectedSidecarUid: null,
              demuxDir: spec.output.output_dir,
              demuxCreateFolder: srcDir ? outDirNorm !== srcDir : true,
              demuxPrefix: spec.output.filename_prefix ?? "",
            };
          } else if (spec.output.mode === "bluray") {
            nextState = {
              ...nextState,
              outputMode: "bluray",
              selectedSidecarUid: null,
              outputPath: spec.output.output_path,
              blurayAsIso: spec.output.as_iso,
            };
          }

          return nextState;
        });

        notify(
          "success",
          tRef.current("app.presetApplied", {
            presetId,
            count: res.decisions.length,
          })
        );
      } catch (err) {
        updateTab(tabId, (tItem) => ({ ...tItem, isBusy: false, busyLabel: null }));
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify, presets, tabs, updateTab]
  );

  const validateTab = useCallback(
    async (tabId: string) => {
      const current = tabs.find((tItem) => tItem.id === tabId);
      if (!current) return;
      const spec = buildJobSpecFromTab(
        current,
        makeUid("val"),
        cleanupPolicyRef.current,
        scratchDirRef.current
      );
      updateTab(tabId, (tItem) => ({
        ...tItem,
        isBusy: true,
        busyLabel: tRef.current("app.validating"),
      }));
      try {
        const report = await ipcApi.validateJob(spec, true);
        updateTab(tabId, (tItem) => ({
          ...tItem,
          validationReport: report,
          activeSubTab: "preflight",
          isBusy: false,
          busyLabel: null,
        }));
        notify(
          report.is_valid ? "success" : "error",
          report.is_valid
            ? tRef.current("app.validationPassed")
            : tRef.current("app.validationFailed")
        );
      } catch (err) {
        updateTab(tabId, (tItem) => ({ ...tItem, isBusy: false, busyLabel: null }));
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify, tabs, updateTab]
  );

  const planTab = useCallback(
    async (tabId: string) => {
      const current = tabs.find((tItem) => tItem.id === tabId);
      if (!current) return;
      const spec = buildJobSpecFromTab(
        current,
        makeUid("plan"),
        cleanupPolicyRef.current,
        scratchDirRef.current
      );
      updateTab(tabId, (tItem) => ({
        ...tItem,
        isBusy: true,
        busyLabel: tRef.current("app.planningDag"),
      }));
      try {
        const report = await ipcApi.validateJob(spec, true);
        if (!report.is_valid) {
          updateTab(tabId, (tItem) => ({
            ...tItem,
            validationReport: report,
            dagPlan: null,
            activeSubTab: "preflight",
            isBusy: false,
            busyLabel: null,
          }));
          notify("error", tRef.current("app.validationFailedBeforeDag"));
          return;
        }
        const plan = await ipcApi.planJob(spec, current.runAutoCropOnPlan, true);
        updateTab(tabId, (tItem) => ({
          ...tItem,
          validationReport: report,
          dagPlan: plan,
          activeSubTab: "preflight",
          isBusy: false,
          busyLabel: null,
        }));
      } catch (err) {
        updateTab(tabId, (tItem) => ({ ...tItem, isBusy: false, busyLabel: null }));
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify, tabs, updateTab]
  );

  const submitTab = useCallback(
    async (tabId: string, startImmediately: boolean) => {
      const current = tabs.find((tItem) => tItem.id === tabId);
      if (!current) return;
      const jobId = `job_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
      const spec = buildJobSpecFromTab(
        current,
        jobId,
        cleanupPolicyRef.current,
        scratchDirRef.current
      );

      updateTab(tabId, (tItem) => ({
        ...tItem,
        isBusy: true,
        busyLabel: tRef.current("app.submittingJob"),
      }));
      try {
        const summary = await ipcApi.submitJob({
          spec,
          max_parallel_cpu: current.maxParallelCpu,
          max_parallel_gpu: current.maxParallelGpu,
          enable_streaming_pipe: true,
          start_immediately: startImmediately,
        });
        updateTab(tabId, (tItem) => ({
          ...tItem,
          isBusy: false,
          busyLabel: null,
          outputPath:
            tItem.outputMode !== "demux" && summary.output_path
              ? summary.output_path
              : tItem.outputPath,
        }));
        setJobs((prev) => [summary, ...prev.filter((j) => j.job_id !== summary.job_id)]);
        const fallbackOutPath =
          spec.output.mode === "demux"
            ? spec.output.output_dir
            : spec.output.mode === "patch_mkv_in_place"
              ? spec.output.target_path
              : spec.output.output_path;
        const submittedJobLabel = formatJobDisplayName(
          summary.output_path ?? fallbackOutPath,
          summary.job_id,
          summary.display_name
        );
        notify(
          "success",
          startImmediately
            ? tRef.current("app.jobStartedImmediately", { jobId: submittedJobLabel })
            : tRef.current("app.jobQueued", { jobId: submittedJobLabel })
        );
      } catch (err) {
        updateTab(tabId, (tItem) => ({ ...tItem, isBusy: false, busyLabel: null }));
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify, tabs, updateTab]
  );

  const detectCropForPath = useCallback(
    async (sourcePath: string): Promise<AutoCropResult | null> => {
      try {
        const res = await ipcApi.cropDetect(sourcePath);
        return res;
      } catch (err) {
        notify("error", extractErrorMessage(err));
        return null;
      }
    },
    [notify]
  );

  const handleOpenJobSpec = async () => {
    try {
      const picked = await open({
        multiple: false,
        title: t("app.openJobSpecTitle"),
        filters: [{ name: "JSON JobSpec", extensions: ["json"] }],
      });
      if (typeof picked !== "string" || !picked) return;
      const spec: JobSpec = await ipcApi.loadJobSpecFile(picked);
      const newTab = createEmptyMuxTab(
        defaultParallelCpuRef.current,
        defaultParallelGpuRef.current,
        hardwareRef.current
      );
      setTabs((prev) => [...prev, newTab]);
      setActiveTabId(newTab.id);
      setActiveNav("multiplexer");
      await addFilesToTab(newTab.id, spec.inputs);
      updateTab(newTab.id, (t) => {
        const trackMap = new Map<string, TrackRowState>();
        t.tracks.forEach((r) => trackMap.set(`${r.sourceInputIndex}:${r.track.index}`, r));
        const nextTracks: TrackRowState[] = [];
        for (const op of spec.track_ops) {
          const row = trackMap.get(`${op.source_input_index}:${op.source_track_index}`);
          if (!row) continue;
          const act = normalizeTrackAction(op.action);
          nextTracks.push({
            ...row,
            lastActiveAction: act.op !== "drop" ? act : row.lastActiveAction,
            operation: { ...op, action: act },
          });
        }
        const baseTracks = nextTracks.length > 0 ? nextTracks : t.tracks;
        const finalTracks =
          spec.output.mode === "demux"
            ? applyDemuxSidecarsFromSpec(
                baseTracks,
                spec.output.sidecars ?? [],
                Boolean(spec.output.extract_rpu),
                Boolean(spec.output.extract_hdr10_plus)
              )
            : baseTracks;
        return {
          ...t,
          tracks: finalTracks,
          selectedSidecarUid: null,
          ...(spec.output.mode === "mux"
            ? {
                outputMode: "mux" as const,
                outputPath: spec.output.output_path,
                targetContainer: spec.output.target_container,
                mp4Faststart: Boolean(spec.output.mp4_faststart),
                mp4DvMuxer: spec.output.mp4_dv_muxer ?? "mp4_box",
              }
            : spec.output.mode === "demux"
              ? {
                  outputMode: "demux" as const,
                  demuxDir: spec.output.output_dir,
                  demuxCreateFolder: spec.inputs[0]
                    ? spec.output.output_dir.replace(/[\\/]+$/, "").toLowerCase() !==
                      dirname(spec.inputs[0]).replace(/[\\/]+$/, "").toLowerCase()
                    : true,
                  demuxPrefix: spec.output.filename_prefix ?? "",
                }
              : spec.output.mode === "bluray"
                ? {
                    outputMode: "bluray" as const,
                    outputPath: spec.output.output_path,
                    blurayAsIso: spec.output.as_iso,
                  }
                : {
                    outputMode: "mux" as const,
                    outputPath: spec.output.target_path,
                  }),
        };
      });
      notify("success", t("app.jobSpecLoaded"));
    } catch (err) {
      notify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const handleSaveJobSpec = async () => {
    const current = tabs.find((tItem) => tItem.id === effectiveTabId);
    if (!current) return;
    try {
      const picked = await save({
        title: t("app.saveJobSpecTitle"),
        defaultPath: "nexusmuxer_job.json",
        filters: [{ name: "JSON", extensions: ["json"] }],
      });
      if (typeof picked !== "string" || !picked) return;
      const spec = buildJobSpecFromTab(
        current,
        `saved_${Date.now().toString(36)}`,
        cleanupPolicyRef.current,
        scratchDirRef.current
      );
      await ipcApi.saveJobSpecFile(picked, spec);
      notify("success", t("app.jobSpecSaved"));
    } catch (err) {
      notify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const handleQuitApp = async () => {
    try {
      await ipcApi.shutdownOwnedDaemon(false);
    } catch {
      // Ignore
    }
    await getCurrentWindow().close();
  };

  const openContextMenu = useCallback(
    (x: number, y: number, items: ContextMenuEntry[]) => {
      setContextMenu({ x, y, items });
    },
    []
  );

  const closeContextMenu = useCallback(() => {
    setContextMenu(null);
  }, []);

  useEffect(() => {
    const suppressNativeMenu = (e: MouseEvent) => {
      e.preventDefault();
    };
    window.addEventListener("contextmenu", suppressNativeMenu);
    return () => window.removeEventListener("contextmenu", suppressNativeMenu);
  }, []);

  const currentTab = tabs.find((t) => t.id === effectiveTabId) ?? tabs[0];
  const activeJobsCount = jobs.filter(
    (j) => j.status === "queued" || j.status === "running"
  ).length;
  const warningCount =
    currentTab?.validationReport?.issues.filter((i) => i.severity === "warning").length ?? 0;
  const errorCount =
    currentTab?.validationReport?.issues.filter((i) => i.severity === "error").length ?? 0;

  const setControlledFieldValue = (
    el: HTMLInputElement | HTMLTextAreaElement,
    nextVal: string
  ) => {
    const proto =
      el instanceof HTMLTextAreaElement
        ? HTMLTextAreaElement.prototype
        : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
    if (setter) {
      setter.call(el, nextVal);
    } else {
      el.value = nextVal;
    }
    el.dispatchEvent(new Event("input", { bubbles: true }));
  };

  useEffect(() => {
    const maxCpu = getMaxCpuParallelism(hardware);
    const maxGpu = getMaxGpuParallelism(hardware);
    const effDefaultCpu =
      defaultParallelCpu != null
        ? Math.max(1, Math.min(maxCpu, defaultParallelCpu))
        : recommendedCpuParallelism(hardware);
    const effDefaultGpu =
      defaultParallelGpu != null && maxGpu > 0
        ? Math.max(1, Math.min(maxGpu, defaultParallelGpu))
        : null;
    setTabs((prev) =>
      prev.map((tabItem) => {
        const nextCpu = tabItem.parallelCpuCustom
          ? Math.max(1, Math.min(maxCpu, tabItem.maxParallelCpu))
          : effDefaultCpu;
        const nextGpu = tabItem.parallelGpuCustom
          ? maxGpu === 0 || tabItem.maxParallelGpu == null
            ? null
            : Math.max(1, Math.min(maxGpu, tabItem.maxParallelGpu))
          : effDefaultGpu;
        if (nextCpu === tabItem.maxParallelCpu && nextGpu === tabItem.maxParallelGpu) {
          return tabItem;
        }
        return {
          ...tabItem,
          maxParallelCpu: nextCpu,
          maxParallelGpu: nextGpu,
        };
      })
    );
  }, [hardware, defaultParallelCpu, defaultParallelGpu]);

  const handleChangeDefaultParallelCpu = useCallback(
    async (val: number | null) => {
      const maxCpu = getMaxCpuParallelism(hardwareRef.current);
      const clamped = val != null ? Math.max(1, Math.min(maxCpu, val)) : null;
      try {
        await ipcApi.saveAppSettings({ default_parallel_cpu: clamped ?? 0 });
        setDefaultParallelCpu(clamped);
        defaultParallelCpuRef.current = clamped;
        notify(
          "success",
          clamped != null
            ? tRef.current("settings.parallel.cpuSavedNotice", { value: clamped })
            : tRef.current("settings.parallel.cpuAutoNotice")
        );
      } catch (err) {
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify]
  );

  const handleChangeDefaultParallelGpu = useCallback(
    async (val: number | null) => {
      const maxGpu = getMaxGpuParallelism(hardwareRef.current);
      const clamped =
        val != null && maxGpu > 0 ? Math.max(1, Math.min(maxGpu, val)) : null;
      try {
        await ipcApi.saveAppSettings({ default_parallel_gpu: clamped ?? 0 });
        setDefaultParallelGpu(clamped);
        defaultParallelGpuRef.current = clamped;
        notify(
          "success",
          clamped != null
            ? tRef.current("settings.parallel.gpuSavedNotice", { value: clamped })
            : tRef.current("settings.parallel.gpuAutoNotice")
        );
      } catch (err) {
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify]
  );

  const handleSaveAutoNamerConfig = useCallback(
    async (cfg: Required<TrackAutoNamerConfig>) => {
      try {
        const saved = await ipcApi.saveAppSettings({ auto_namer: cfg });
        const norm = normalizeAutoNamerConfig(saved.auto_namer ?? cfg);
        setAutoNamerConfig(norm);
        notify("success", tRef.current("autoNamer.savedDefaultNotice"));
      } catch (err) {
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify]
  );

  const rebuildTabFromPatchedGraph = useCallback(
    (
      tabId: string,
      targetPath: string,
      graph: MediaGraph,
      undoSnapshotId: string | null
    ) => {
      updateTab(tabId, (prev) => {
        const prevSelectedTrack = prev.tracks.find((r) => r.uid === prev.selectedTrackUid);
        const prevSelIndex = prevSelectedTrack?.track.index ?? null;
        const sourceUid = makeUid("src");
        const nextSource: SourceEntry = {
          uid: sourceUid,
          path: targetPath,
          graph,
        };
        const nextTracks: TrackRowState[] = graph.tracks.map((tr) => ({
          uid: makeUid("trk"),
          sourceUid,
          sourceInputIndex: 0,
          track: tr,
          lastActiveAction: { op: "copy" },
          demuxSidecars: createDemuxSidecarsForTrack(tr, makeUid),
          operation: {
            source_input_index: 0,
            source_track_index: tr.index,
            action: { op: "copy" },
            override_language: null,
            override_title: null,
            set_default: null,
            set_forced: null,
            set_flags: {},
            delay_ms_override: null,
            frame_rate_override: null,
            demux_filename_override: null,
          },
        }));
        const reselected =
          prevSelIndex != null
            ? nextTracks.find((r) => r.track.index === prevSelIndex) ?? nextTracks[0]
            : nextTracks[0];
        return {
          ...prev,
          sources: [nextSource],
          tracks: nextTracks,
          selectedSourceUid: sourceUid,
          selectedTrackUid: reselected?.uid ?? null,
          selectedSidecarUid: null,
          lastUndoSnapshotId: undoSnapshotId,
          validationReport: null,
          dagPlan: null,
          isBusy: false,
          busyLabel: null,
        };
      });
    },
    [updateTab]
  );

  const handlePatchTabInPlace = useCallback(
    async (tabId: string, spec: MkvHeaderPatchSpec) => {
      updateTab(tabId, (prev) => ({
        ...prev,
        isBusy: true,
        busyLabel: tRef.current("inPlace.applyingBusy"),
      }));
      try {
        const res = await ipcApi.patchMkvHeaders(spec);
        rebuildTabFromPatchedGraph(
          tabId,
          res.target_path,
          res.updated_graph,
          res.undo_snapshot_id ?? null
        );
        notify(
          "success",
          tRef.current("app.inPlacePatched", {
            count: res.changes_applied,
            ms: res.elapsed_ms,
          })
        );
        for (const w of res.warnings ?? []) {
          notify("info", w);
        }
      } catch (err) {
        updateTab(tabId, (prev) => ({ ...prev, isBusy: false, busyLabel: null }));
        throw err;
      }
    },
    [notify, rebuildTabFromPatchedGraph, updateTab]
  );

  const handleRevertTabInPlace = useCallback(
    async (tabId: string, snapshotId: string) => {
      updateTab(tabId, (prev) => ({
        ...prev,
        isBusy: true,
        busyLabel: tRef.current("inPlace.revertingBusy"),
      }));
      try {
        const res = await ipcApi.revertMkvHeaderPatch(snapshotId);
        rebuildTabFromPatchedGraph(tabId, res.target_path, res.updated_graph, null);
        notify("success", tRef.current("app.inPlaceReverted", { ms: res.elapsed_ms }));
      } catch (err) {
        updateTab(tabId, (prev) => ({ ...prev, isBusy: false, busyLabel: null }));
        notify("error", extractErrorMessage(err, tRef.current("common.unexpectedError")));
      }
    },
    [notify, rebuildTabFromPatchedGraph, updateTab]
  );

  const handleGlobalContextMenu = (e: React.MouseEvent<HTMLDivElement>) => {
    e.preventDefault();
    const target = e.target as HTMLElement | null;

    if (
      target &&
      (target instanceof HTMLTextAreaElement ||
        (target instanceof HTMLInputElement &&
          ["text", "number", "search", "url", "email", "tel", "password"].includes(
            target.type
          )))
    ) {
      const editable = target;
      const start = editable.selectionStart ?? 0;
      const end = editable.selectionEnd ?? 0;
      const hasSel = end > start;
      const selectedSlice = hasSel ? editable.value.slice(start, end) : "";
      const isReadOnly = editable.readOnly || editable.disabled;

      openContextMenu(e.clientX, e.clientY, [
        {
          id: "edit-cut",
          label: t("common.cut"),
          icon: <Scissors size={14} />,
          shortcut: "Ctrl+X",
          disabled: !hasSel || isReadOnly,
          onSelect: () => {
            void navigator.clipboard.writeText(selectedSlice).catch(() => {});
            const next = editable.value.slice(0, start) + editable.value.slice(end);
            setControlledFieldValue(editable, next);
            editable.focus();
            editable.setSelectionRange(start, start);
          },
        },
        {
          id: "edit-copy",
          label: t("common.copy"),
          icon: <Copy size={14} />,
          shortcut: "Ctrl+C",
          disabled: !hasSel,
          onSelect: () => {
            void navigator.clipboard.writeText(selectedSlice).catch(() => {});
          },
        },
        {
          id: "edit-paste",
          label: t("common.paste"),
          icon: <Clipboard size={14} />,
          shortcut: "Ctrl+V",
          disabled: isReadOnly,
          onSelect: () => {
            void navigator.clipboard
              .readText()
              .then((clip) => {
                const next =
                  editable.value.slice(0, start) + clip + editable.value.slice(end);
                setControlledFieldValue(editable, next);
                editable.focus();
                const caret = start + clip.length;
                editable.setSelectionRange(caret, caret);
              })
              .catch(() => notify("error", t("common.clipboardReadFailed")));
          },
        },
        { type: "separator", id: "edit-sep-1" },
        {
          id: "edit-select-all",
          label: t("common.selectAll"),
          shortcut: "Ctrl+A",
          disabled: editable.value.length === 0,
          onSelect: () => {
            editable.focus();
            editable.select();
          },
        },
      ]);
      return;
    }

    const selectedText = window.getSelection()?.toString() ?? "";
    const items: ContextMenuEntry[] = [];

    if (selectedText.trim()) {
      items.push(
        {
          id: "global-copy-sel",
          label: t("common.copySelectedText"),
          icon: <Copy size={14} />,
          shortcut: "Ctrl+C",
          onSelect: () => {
            void navigator.clipboard
              .writeText(selectedText)
              .then(() => notify("info", t("common.selectedTextCopied")))
              .catch(() => notify("error", t("common.clipboardCopyFailed")));
          },
        },
        { type: "separator", id: "global-sep-sel" }
      );
    }

    if (activeNav === "multiplexer" && currentTab) {
      items.push(
        {
          id: "global-add-files",
          label: t("menu.addSourceFiles"),
          icon: <FilePlus2 size={14} />,
          onSelect: () => {
            void open({ multiple: true, title: t("app.selectSourcesTitle") }).then((sel) => {
              if (!sel) return;
              const arr = Array.isArray(sel) ? sel : [sel];
              if (arr.length > 0) void addFilesToTab(currentTab.id, arr);
            });
          },
        },
        {
          id: "global-new-tab",
          label: t("menu.newMuxTab"),
          icon: <Plus size={14} />,
          onSelect: handleNewTab,
        },
        {
          id: "global-validate",
          label: t("menu.preflightValidation"),
          icon: <CheckCircle2 size={14} />,
          disabled: currentTab.sources.length === 0 || currentTab.isBusy,
          onSelect: () => void validateTab(currentTab.id),
        },
        {
          id: "global-plan",
          label: t("menu.dagPreview"),
          icon: <GitBranch size={14} />,
          disabled: currentTab.sources.length === 0 || currentTab.isBusy,
          onSelect: () => void planTab(currentTab.id),
        },
        { type: "separator", id: "global-sep-nav" }
      );
    }

    items.push(
      {
        id: "global-nav-queue",
        label: t("app.goToQueue"),
        icon: <ListOrdered size={14} />,
        disabled: activeNav === "queue",
        onSelect: () => setActiveNav("queue"),
      },
      {
        id: "global-reconnect",
        label: t("menu.reconnectDaemon"),
        icon: <RefreshCw size={14} />,
        onSelect: () => void handleReconnect(),
      }
    );

    openContextMenu(e.clientX, e.clientY, items);
  };

  return (
    <div className="app-shell" onContextMenu={handleGlobalContextMenu}>
      <MenuBar
        meta={meta}
        daemonInfo={daemonInfo}
        activeNav={activeNav}
        availableUpdate={availableUpdate}
        onNavigate={setActiveNav}
        onNewMuxTab={handleNewTab}
        onAddSourceFiles={() => {
          if (!currentTab) return;
          void open({ multiple: true, title: t("app.selectSourcesTitle") }).then((sel) => {
            if (!sel) return;
            const arr = Array.isArray(sel) ? sel : [sel];
            if (arr.length > 0) void addFilesToTab(currentTab.id, arr);
          });
        }}
        onOpenJobSpec={() => void handleOpenJobSpec()}
        onSaveJobSpec={() => void handleSaveJobSpec()}
        onValidateCurrent={() => currentTab && void validateTab(currentTab.id)}
        onPlanCurrent={() => currentTab && void planTab(currentTab.id)}
        onStartMuxCurrent={() => currentTab && void submitTab(currentTab.id, true)}
        onReconnectDaemon={() => void handleReconnect()}
        onCheckUpdates={() => void runUpdateCheck(true)}
        onOpenUpdateModal={() => {
          if (availableUpdate) setUpdateModalOpen(true);
        }}
        onQuitApp={() => void handleQuitApp()}
      />

      <div className="app-body">
        <Sidebar
          active={activeNav}
          onSelect={setActiveNav}
          activeJobsCount={activeJobsCount}
          toolchainReady={toolchain?.core_ready ?? false}
        />

        <main className="main-workspace">
          {activeNav === "multiplexer" && (
            <MultiplexerView
              tabs={tabs}
              activeTabId={effectiveTabId}
              presets={presets}
              hardware={hardware}
              autoNamerConfig={autoNamerConfig}
              onSaveAutoNamerConfig={handleSaveAutoNamerConfig}
              onPatchInPlace={handlePatchTabInPlace}
              onRevertInPlace={handleRevertTabInPlace}
              onSelectTab={setActiveTabId}
              onNewTab={handleNewTab}
              onCloseTab={handleCloseTab}
              onUpdateTab={updateTab}
              onAddFilesToTab={addFilesToTab}
              onApplyPresetToTab={applyPresetToTab}
              onValidateTab={validateTab}
              onPlanTab={planTab}
              onSubmitTab={submitTab}
              onDetectCrop={detectCropForPath}
              onResolveOutputPath={resolveTabOutputPath}
              onOpenContextMenu={openContextMenu}
              onInspectSourcePath={(path) => {
                setPendingInfoPath(path);
                setActiveNav("info");
              }}
              visionLlmStatus={visionLlmStatus}
              visionLlmInstalling={visionLlmInstalling}
              visionLlmProgress={visionLlmProgress}
              onInstallVisionLlm={handleInstallVisionLlm}
              onCancelVisionLlmInstall={handleCancelVisionLlmInstall}
              onNotify={notify}
            />
          )}

          {(infoMounted || activeNav === "info") && (
            <div
              className="view-keepalive"
              style={{ display: activeNav === "info" ? "flex" : "none" }}
              aria-hidden={activeNav !== "info"}
            >
              <Suspense
                fallback={
                  <div className="empty-drop-hint">{t("common.loadingView")}</div>
                }
              >
                <InfoToolView
                  isActive={activeNav === "info"}
                  initialPath={pendingInfoPath}
                  onInitialPathConsumed={clearPendingInfoPath}
                  onNotify={notify}
                />
              </Suspense>
            </div>
          )}

          <Suspense
            fallback={
              <div className="empty-drop-hint">{t("common.loadingView")}</div>
            }
          >
            {activeNav === "batch" && (
              <BatchView
                presets={presets}
                hardware={hardware}
                cleanupPolicy={cleanupPolicy}
                scratchDir={scratchDir}
                defaultParallelCpu={defaultParallelCpu}
                defaultParallelGpu={defaultParallelGpu}
                autoNamerConfig={autoNamerConfig}
                onBatchSubmitted={() => {
                  void refreshJobs();
                  setActiveNav("queue");
                }}
                onNotify={notify}
              />
            )}

            {activeNav === "presets" && (
              <PresetEditorView
                presets={presets}
                hardware={hardware}
                onPresetsChanged={refreshPresets}
                onNotify={notify}
              />
            )}

            {activeNav === "queue" && (
              <QueueView
                jobs={jobs}
                logs={logs}
                nodeMetrics={nodeMetrics}
                onRefresh={refreshJobs}
                onClearLogs={() => setLogs([])}
                onOpenContextMenu={openContextMenu}
                onNotify={notify}
              />
            )}

            {activeNav === "system" && (
              <SystemView
                daemonInfo={daemonInfo}
                toolchain={toolchain}
                hardware={hardware}
                onRefresh={() => refreshSystemAndData(true)}
                onReconnect={handleReconnect}
              />
            )}

            {activeNav === "settings" && (
              <SettingsView
                currentVersion={meta?.app_version ?? "1.8.0"}
                hardware={hardware}
                autoCheckUpdates={autoCheckUpdates}
                cleanupPolicy={cleanupPolicy}
                scratchDir={scratchDir}
                defaultParallelCpu={defaultParallelCpu}
                defaultParallelGpu={defaultParallelGpu}
                skippedUpdateVersion={skippedUpdateVersion}
                checkingUpdates={checkingUpdates}
                availableUpdate={availableUpdate}
                lastUpdateStatus={lastUpdateStatus}
                onToggleAutoCheckUpdates={handleToggleAutoCheckUpdates}
                onChangeCleanupPolicy={handleChangeCleanupPolicy}
                onChangeScratchDir={handleChangeScratchDir}
                onChangeDefaultParallelCpu={handleChangeDefaultParallelCpu}
                onChangeDefaultParallelGpu={handleChangeDefaultParallelGpu}
                onClearSkippedVersion={handleClearSkippedVersion}
                onManualCheckUpdates={() => runUpdateCheck(true)}
                onOpenUpdateModal={() => {
                  if (availableUpdate) setUpdateModalOpen(true);
                }}
                visionLlmStatus={visionLlmStatus}
                visionLlmInstalling={visionLlmInstalling}
                visionLlmProgress={visionLlmProgress}
                onInstallVisionLlm={handleInstallVisionLlm}
                onCancelVisionLlmInstall={handleCancelVisionLlmInstall}
                onUninstallVisionLlm={handleUninstallVisionLlm}
                onNotify={notify}
              />
            )}
          </Suspense>
        </main>
      </div>

      <StatusBar
        daemonInfo={daemonInfo}
        daemonError={daemonError}
        hardware={hardware}
        jobs={jobs}
        nodeMetrics={nodeMetrics}
        warningCount={warningCount}
        errorCount={errorCount}
        onReconnect={() => void handleReconnect()}
        onOpenQueue={() => setActiveNav("queue")}
      />

      {toasts.length > 0 && (
        <div className="toast-stack">
          {toasts.map((toast) => (
            <div
              key={toast.id}
              className={`toast-item ${toast.kind}`}
              role={toast.kind === "error" ? "alert" : "status"}
            >
              <span>{toast.text}</span>
              <button
                type="button"
                className="btn btn-sm btn-icon toast-close-btn"
                title={t("common.close")}
                aria-label={t("common.close")}
                onClick={() => setToasts((prev) => prev.filter((x) => x.id !== toast.id))}
              >
                <X size={12} />
              </button>
            </div>
          ))}
        </div>
      )}

      <ContextMenu state={contextMenu} onClose={closeContextMenu} />

      {updateModalOpen && availableUpdate && (
        <UpdateModal
          currentVersion={meta?.app_version ?? "1.7.0"}
          release={availableUpdate}
          hasRunningJobs={jobs.some((j) => j.status === "running")}
          onClose={() => setUpdateModalOpen(false)}
          onSkipVersion={handleSkipUpdateVersion}
          onNotify={notify}
        />
      )}
    </div>
  );
};
