export * from "./protocol.generated";
import type {
  AudioSpeedConversion,
  CleanupPolicy,
  ContainerFormat,
  CropBox,
  DagPlan,
  DemuxSidecarSpec,
  DvProcessingMode,
  FelBakeEncoderBackend,
  Hdr10PlusProcessingMode,
  JobOutputMode,
  JobSpec,
  MediaGraph,
  Mp4DvMuxerMode,
  Rational,
  TargetAudioCodec,
  TargetSubtitleFormat,
  TargetVideoCodec,
  Track,
  TrackAction,
  TrackOperation,
  ValidationReport,
  VideoCropMode,
  VideoEncoderBackend,
  VideoFpsChangeMode,
  VideoHdrEncodeMode,
  VideoRateControl,
} from "./protocol.generated";

export type HdrProcessingAction =
  | {
      op: "process_hdr";
      mode: "convert_dv7_to81";
      crop_rpu: boolean;
      explicit_crop?: CropBox | null;
    }
  | {
      op: "process_hdr";
      mode: "bake_dv7_fel_to81";
      backend: FelBakeEncoderBackend;
      gpu_device_id?: number | null;
      quality: number;
      preset?: string | null;
      crop: VideoCropMode;
      use_vs_resizer: boolean;
    }
  | {
      op: "process_hdr";
      mode: "strip_dolby_vision_to_hdr10";
    }
  | {
      op: "process_hdr";
      mode: "strip_hdr10_plus";
    }
  | {
      op: "process_hdr";
      mode: "convert_hdr10_plus_to_dv81";
    }
  | {
      op: "process_hdr";
      mode: "inject_rpu";
      rpu_input_index: number;
      crop_rpu: boolean;
      explicit_crop?: CropBox | null;
    }
  | {
      op: "process_hdr";
      mode: "inject_hdr10_plus";
      json_input_index: number;
    }
  | {
      op: "process_hdr";
      mode: "extract_rpu_only";
      convert_to_81: boolean;
      crop_rpu: boolean;
    }
  | {
      op: "process_hdr";
      mode: "demux_dv_layers";
      include_el: boolean;
    }
  | {
      op: "process_hdr";
      mode: "advanced";
      dolby_vision: DvProcessingMode;
      hdr10_plus: Hdr10PlusProcessingMode;
    };

/** Normalizes any non-demux `HdrProcessingAction` into a composable `(dolby_vision, hdr10_plus)` pair. */
export function toAdvancedHdrPair(action: HdrProcessingAction): {
  dolby_vision: DvProcessingMode;
  hdr10_plus: Hdr10PlusProcessingMode;
} {
  switch (action.mode) {
    case "advanced":
      return {
        dolby_vision: action.dolby_vision ?? { dv_op: "keep" },
        hdr10_plus: action.hdr10_plus ?? { hdr10p_op: "keep" },
      };
    case "convert_dv7_to81":
      return {
        dolby_vision: {
          dv_op: "convert_profile",
          target_profile: "profile81_lossless",
          crop_rpu: action.crop_rpu,
          explicit_crop: action.explicit_crop ?? null,
        },
        hdr10_plus: { hdr10p_op: "keep" },
      };
    case "bake_dv7_fel_to81":
      return {
        dolby_vision: {
          dv_op: "bake_dv7_fel_to81",
          backend: action.backend,
          gpu_device_id: action.gpu_device_id ?? null,
          quality: action.quality,
          preset: action.preset ?? null,
          crop: action.crop,
          use_vs_resizer: action.use_vs_resizer,
        },
        hdr10_plus: { hdr10p_op: "keep" },
      };
    case "strip_dolby_vision_to_hdr10":
      return {
        dolby_vision: { dv_op: "strip" },
        hdr10_plus: { hdr10p_op: "keep" },
      };
    case "strip_hdr10_plus":
      return {
        dolby_vision: { dv_op: "keep" },
        hdr10_plus: { hdr10p_op: "strip" },
      };
    case "convert_hdr10_plus_to_dv81":
      return {
        dolby_vision: { dv_op: "keep" },
        hdr10_plus: {
          hdr10p_op: "convert_to_dv81",
          peak_source: "histogram",
          drop_hdr10_plus_after: false,
        },
      };
    case "inject_rpu":
      return {
        dolby_vision: {
          dv_op: "inject_rpu",
          rpu_input_index: action.rpu_input_index,
          crop_rpu: action.crop_rpu,
          explicit_crop: action.explicit_crop ?? null,
        },
        hdr10_plus: { hdr10p_op: "keep" },
      };
    case "inject_hdr10_plus":
      return {
        dolby_vision: { dv_op: "keep" },
        hdr10_plus: {
          hdr10p_op: "inject_json",
          json_input_index: action.json_input_index,
        },
      };
    case "extract_rpu_only":
    case "demux_dv_layers":
      return {
        dolby_vision: { dv_op: "keep" },
        hdr10_plus: { hdr10p_op: "keep" },
      };
  }
}

export type DemuxSidecarType = "dv_rpu" | "dv_bl" | "dv_el" | "hdr10_plus";

export interface DemuxSidecarRowState {
  uid: string;
  sidecarType: DemuxSidecarType;
  enabled: boolean;
  convertTo81: boolean;
  cropRpu: boolean;
  filenameOverride: string | null;
}

export function createDemuxSidecarsForTrack(
  track: Track,
  makeUidFn: (prefix: string) => string
): DemuxSidecarRowState[] {
  if (track.kind !== "video" || track.details.type !== "video") {
    return [];
  }
  const list: DemuxSidecarRowState[] = [];
  const dv = track.details.hdr.dolby_vision;
  if (dv) {
    list.push({
      uid: makeUidFn("sc_rpu"),
      sidecarType: "dv_rpu",
      enabled: true,
      convertTo81: false,
      cropRpu: false,
      filenameOverride: null,
    });
    list.push({
      uid: makeUidFn("sc_bl"),
      sidecarType: "dv_bl",
      enabled: false,
      convertTo81: false,
      cropRpu: false,
      filenameOverride: null,
    });
    if (dv.profile === "profile7") {
      list.push({
        uid: makeUidFn("sc_el"),
        sidecarType: "dv_el",
        enabled: false,
        convertTo81: false,
        cropRpu: false,
        filenameOverride: null,
      });
    }
  }
  if (track.details.hdr.has_hdr10_plus) {
    list.push({
      uid: makeUidFn("sc_h10p"),
      sidecarType: "hdr10_plus",
      enabled: true,
      convertTo81: false,
      cropRpu: false,
      filenameOverride: null,
    });
  }
  return list;
}

export type NormalizedTrackAction =
  | { op: "copy" }
  | { op: "drop" }
  | HdrProcessingAction
  | {
      op: "transcode_video";
      backend: VideoEncoderBackend;
      codec: TargetVideoCodec;
      gpu_device_id?: number | null;
      rate_control: VideoRateControl;
      preset?: string | null;
      bit_depth: number;
      hdr_mode: VideoHdrEncodeMode;
      crop: VideoCropMode;
      resize?: [number, number] | null;
      target_fps?: Rational | null;
      fps_mode?: VideoFpsChangeMode;
      preserve_audio_pitch?: boolean;
    }
  | {
      op: "transcode_audio";
      target_codec: TargetAudioCodec;
      bitrate_kbps?: number | null;
      channels?: number | null;
      sample_rate_hz?: number | null;
      speed_conversion?: AudioSpeedConversion | null;
    }
  | { op: "extract_audio_core" }
  | {
      op: "ocr_subtitle";
      target_format: TargetSubtitleFormat;
      language?: string | null;
      fix_common_errors: boolean;
    };

export function normalizeTrackAction(raw: TrackAction): NormalizedTrackAction {
  const anyAction = raw as Record<string, unknown>;
  if (typeof anyAction.mode === "string" && (!("op" in anyAction) || anyAction.op === "process_hdr")) {
    return {
      ...(anyAction as Omit<HdrProcessingAction, "op">),
      op: "process_hdr",
    } as HdrProcessingAction;
  }
  return raw as NormalizedTrackAction;
}

export function toWireTrackAction(action: NormalizedTrackAction): TrackAction {
  return action as unknown as TrackAction;
}

export interface NormalizedTrackOperation extends Omit<TrackOperation, "action"> {
  action: NormalizedTrackAction;
}

export interface AppMeta {
  app_version: string;
  protocol_version: string;
  pipe_name: string;
}

export type ThemePreference = "system" | "dark" | "light";

export interface AppSettings {
  language: string | null;
  theme: ThemePreference;
  auto_check_updates: boolean;
  clean_temp_on_failure: boolean;
  skipped_update_version?: string | null;
  settings_path: string;
}

export type UpdateInstallKind = "installed" | "portable";

export type AuthenticodeStatus = "trusted" | "self_signed" | "unsigned" | "not_applicable";

export interface UpdateReleaseInfo {
  version: string;
  tag_name: string;
  release_name: string;
  body: string;
  published_at?: string | null;
  html_url: string;
  install_kind: UpdateInstallKind;
  asset_name?: string | null;
  asset_url?: string | null;
  asset_size?: number | null;
  checksums_url?: string | null;
  can_auto_install: boolean;
}

export interface UpdateCheckResult {
  status: "disabled" | "up_to_date" | "update_available";
  current_version: string;
  install_kind: UpdateInstallKind;
  release?: UpdateReleaseInfo | null;
  skipped: boolean;
}

export interface UpdateProgressEvent {
  stage: "fetching_checksums" | "downloading" | "verifying" | "launching" | "completed" | "cancelled";
  downloaded_bytes: number;
  total_bytes?: number | null;
  percent?: number | null;
  speed_mb_s?: number | null;
}

export interface UpdateInstallResult {
  launched_installer: boolean;
  file_path: string;
  sha256: string;
  authenticode_status: AuthenticodeStatus;
}

export interface DaemonConnectionInfo {
  connected: boolean;
  protocol_version: string;
  daemon_version: string;
  pipe_name: string;
  spawned_by_gui: boolean;
  daemon_exe?: string | null;
}

export interface DaemonStatusEvent {
  connected: boolean;
  message?: string | null;
}

export interface IpcCommandError {
  code: number;
  message: string;
  details?: unknown;
}

export interface SourceEntry {
  uid: string;
  path: string;
  graph: MediaGraph;
}

export interface TrackRowState {
  uid: string;
  sourceUid: string;
  sourceInputIndex: number;
  track: Track;
  operation: NormalizedTrackOperation;
  lastActiveAction: NormalizedTrackAction;
  demuxSidecars?: DemuxSidecarRowState[];
}

export type MuxSubTab = "source" | "output" | "presets" | "preflight";

export interface MuxTabState {
  id: string;
  activeSubTab: MuxSubTab;
  sources: SourceEntry[];
  tracks: TrackRowState[];
  selectedSourceUid: string | null;
  selectedTrackUid: string | null;
  selectedSidecarUid: string | null;
  outputMode: "mux" | "demux" | "bluray";
  outputPath: string;
  demuxDir: string;
  demuxCreateFolder: boolean;
  demuxPrefix: string;
  targetContainer: ContainerFormat;
  mp4Faststart: boolean;
  mp4DvMuxer: Mp4DvMuxerMode;
  muxTitle: string;
  keepChapters: boolean;
  keepAttachments: boolean;
  externalChaptersInput: number | null;
  blurayAsIso: boolean;
  extractChapters: boolean;
  extractAttachments: boolean;
  scratchDir: string;
  cleanupPolicy: CleanupPolicy;
  verifyOutput: boolean;
  enableStreamingPipe: boolean;
  maxParallelCpu: number;
  maxParallelGpu: number | null;
  appliedPresetId: string | null;
  presetDecisions: string[];
  presetWarnings: string[];
  validationReport: ValidationReport | null;
  dagPlan: DagPlan | null;
  runAutoCropOnPlan: boolean;
  isBusy: boolean;
  busyLabel: string | null;
}

export type AppNavSection =
  | "multiplexer"
  | "batch"
  | "info"
  | "presets"
  | "queue"
  | "system"
  | "settings";

export function buildJobSpecFromTab(tab: MuxTabState, jobId: string): JobSpec {
  const inputs = tab.sources.map((s) => s.path);
  const inputIndexByUid = new Map<string, number>();
  tab.sources.forEach((s, idx) => inputIndexByUid.set(s.uid, idx));

  const track_ops: TrackOperation[] = tab.tracks.map((row) => {
    const sourceIdx = inputIndexByUid.get(row.sourceUid) ?? row.operation.source_input_index;
    return {
      ...row.operation,
      source_input_index: sourceIdx,
      action: toWireTrackAction(row.operation.action),
    };
  });

  let output: JobOutputMode;
  const chapterRows = tab.tracks.filter((row) => row.track.kind === "chapters");
  const hasEnabledChapterRow = chapterRows.some((row) => row.operation.action.op !== "drop");
  const effectiveKeepChapters = chapterRows.length > 0 ? hasEnabledChapterRow : tab.keepChapters;
  const effectiveExtractChapters =
    chapterRows.length > 0 ? hasEnabledChapterRow : tab.extractChapters;
  if (tab.outputMode === "demux") {
    const sidecars: DemuxSidecarSpec[] = [];
    for (const row of tab.tracks) {
      const sourceIdx = inputIndexByUid.get(row.sourceUid) ?? row.operation.source_input_index;
      for (const sc of row.demuxSidecars ?? []) {
        if (!sc.enabled) continue;
        const filename_override = sc.filenameOverride?.trim() ? sc.filenameOverride.trim() : null;
        if (sc.sidecarType === "dv_rpu") {
          sidecars.push({
            source_input_index: sourceIdx,
            source_track_index: row.track.index,
            kind: {
              sidecar: "dolby_vision_rpu",
              convert_to_81: sc.convertTo81,
              crop_rpu: sc.cropRpu,
            },
            filename_override,
          });
        } else if (sc.sidecarType === "dv_bl") {
          sidecars.push({
            source_input_index: sourceIdx,
            source_track_index: row.track.index,
            kind: { sidecar: "dolby_vision_base_layer" },
            filename_override,
          });
        } else if (sc.sidecarType === "dv_el") {
          sidecars.push({
            source_input_index: sourceIdx,
            source_track_index: row.track.index,
            kind: { sidecar: "dolby_vision_enhancement_layer" },
            filename_override,
          });
        } else if (sc.sidecarType === "hdr10_plus") {
          sidecars.push({
            source_input_index: sourceIdx,
            source_track_index: row.track.index,
            kind: { sidecar: "hdr10_plus_json" },
            filename_override,
          });
        }
      }
    }
    output = {
      mode: "demux",
      output_dir: tab.demuxDir.trim() || tab.outputPath.trim(),
      filename_prefix: tab.demuxPrefix.trim() ? tab.demuxPrefix.trim() : null,
      extract_chapters: effectiveExtractChapters,
      extract_attachments: tab.extractAttachments,
      extract_rpu: false,
      extract_hdr10_plus: false,
      sidecars,
    };
  } else if (tab.outputMode === "bluray") {
    output = {
      mode: "bluray",
      output_path: tab.outputPath.trim(),
      as_iso: tab.blurayAsIso,
    };
  } else {
    output = {
      mode: "mux",
      output_path: tab.outputPath.trim(),
      target_container: tab.targetContainer,
      title: tab.muxTitle.trim() ? tab.muxTitle.trim() : null,
      keep_chapters: effectiveKeepChapters,
      keep_attachments: tab.keepAttachments,
      external_chapters_input: tab.externalChaptersInput,
      mp4_faststart: tab.mp4Faststart,
      mp4_dv_muxer: tab.mp4DvMuxer,
    };
  }

  return {
    job_id: jobId,
    inputs,
    output,
    scratch_dir: tab.scratchDir.trim() ? tab.scratchDir.trim() : null,
    track_ops,
    cleanup_policy: tab.cleanupPolicy,
    verify_output: tab.verifyOutput,
  };
}
