export * from "./protocol.generated";
import type {
  AudioSpeedConversion,
  CleanupPolicy,
  ContainerFormat,
  CropBox,
  DagPlan,
  FelBakeEncoderBackend,
  JobOutputMode,
  JobSpec,
  MediaGraph,
  TargetAudioCodec,
  TargetSubtitleFormat,
  TargetVideoCodec,
  Track,
  TrackAction,
  TrackOperation,
  ValidationReport,
  VideoCropMode,
  VideoEncoderBackend,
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
    };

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
  settings_path: string;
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
}

export type MuxSubTab = "source" | "output" | "presets" | "preflight";

export interface MuxTabState {
  id: string;
  activeSubTab: MuxSubTab;
  sources: SourceEntry[];
  tracks: TrackRowState[];
  selectedSourceUid: string | null;
  selectedTrackUid: string | null;
  outputMode: "mux" | "demux" | "bluray";
  outputPath: string;
  demuxDir: string;
  demuxCreateFolder: boolean;
  demuxPrefix: string;
  targetContainer: ContainerFormat;
  muxTitle: string;
  keepChapters: boolean;
  keepAttachments: boolean;
  externalChaptersInput: number | null;
  blurayAsIso: boolean;
  extractChapters: boolean;
  extractAttachments: boolean;
  extractRpu: boolean;
  extractHdr10Plus: boolean;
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
    const hasActiveVideo = tab.tracks.some(
      (row) => row.track.kind === "video" && row.operation.action.op !== "drop"
    );
    output = {
      mode: "demux",
      output_dir: tab.demuxDir.trim() || tab.outputPath.trim(),
      filename_prefix: tab.demuxPrefix.trim() ? tab.demuxPrefix.trim() : null,
      extract_chapters: effectiveExtractChapters,
      extract_attachments: tab.extractAttachments,
      extract_rpu: hasActiveVideo && tab.extractRpu,
      extract_hdr10_plus: hasActiveVideo && tab.extractHdr10Plus,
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
