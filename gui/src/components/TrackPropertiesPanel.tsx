import React, { useMemo, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Download,
  Info,
  Loader2,
  RotateCcw,
  Scan,
  ShieldAlert,
  X,
} from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import { ClampedNumberInput } from "./ClampedNumberInput";
import { ThemedCombobox } from "./ThemedCombobox";
import { BCP47_LANGUAGE_OPTIONS } from "../utils/autoNamer";
import {
  defaultPaddleOcrParams,
  defaultTesseractOcrParams,
  defaultVisionLlmOcrParams,
  toAdvancedHdrPair,
  type AutoCropResult,
  type ContainerFormat,
  type DemuxSidecarRowState,
  type DvConvertTargetProfile,
  type DvFelAnalysis,
  type DvProcessingMode,
  type FelBakeEncoderBackend,
  type HardwareCapabilities,
  type Hdr10PlusPeakSource,
  type Hdr10PlusProcessingMode,
  type Mp4DvMuxerMode,
  type NormalizedTrackAction,
  type NormalizedTrackOperation,
  type OcrAddonProgressEvent,
  type OcrEngineKind,
  type PaddleExecutionProvider,
  type Rational,
  type SourceEntry,
  type TargetAudioCodec,
  type TargetSubtitleFormat,
  type TargetVideoCodec,
  type Track,
  type TrackRowState,
  type VideoEncoderBackend,
  type VideoFpsChangeMode,
  type VisionLlmAcceleration,
  type VisionLlmAddonStatus,
} from "../types/ipc";
import {
  clampQualityToRange,
  formatBitrate,
  formatBytes,
  formatDurationMs,
  formatDvProfile,
  formatRational,
  getAvailableFelBakeBackends,
  getAvailableVideoBackendGroups,
  getDefaultFelBakePreset,
  getDefaultPresetForBackend,
  getFelBakePresets,
  getFelQualityRange,
  getPreferredEncoderForWorkload,
  getPreferredFelBakeBackend,
  getPresetsForBackend,
  getVendorForBackend,
  getVideoQualityRange,
  gpuSupportsCodecEncode,
  hasExtractableAudioCore,
  isCpuBackend,
  isFfmpegNvencAvailable,
  parseCustomFpsInput,
  withRangeLabel,
} from "../utils/format";
import {
  getLocalizedOcrLanguages,
  isKnownOcrLanguageCode,
  normalizeOcrLanguageCode,
} from "../utils/ocrLanguages";

interface TrackPropertiesPanelProps {
  outputMode: "mux" | "demux" | "bluray";
  targetContainer: ContainerFormat;
  mp4DvMuxer: Mp4DvMuxerMode;
  mp4Faststart: boolean;
  onChangeMp4DvMuxer: (mode: Mp4DvMuxerMode) => void;
  onChangeMp4Faststart: (enabled: boolean) => void;
  selectedRow: TrackRowState | null;
  selectedSidecar: { parentRow: TrackRowState; sidecar: DemuxSidecarRowState } | null;
  sources: SourceEntry[];
  hardware: HardwareCapabilities | null;
  isBusy: boolean;
  onUpdateRow: (
    uid: string,
    updater: (row: TrackRowState) => TrackRowState
  ) => void;
  onUpdateSidecar: (
    parentUid: string,
    sidecarUid: string,
    updater: (sc: DemuxSidecarRowState) => DemuxSidecarRowState
  ) => void;
  onDetectCrop: (sourceIndex: number) => Promise<AutoCropResult | null>;
  visionLlmStatus: VisionLlmAddonStatus | null;
  visionLlmInstalling: boolean;
  visionLlmProgress: OcrAddonProgressEvent | null;
  onInstallVisionLlm: () => Promise<void>;
  onCancelVisionLlmInstall: () => Promise<void>;
}

const FPS_PRESETS: Array<{ value: string; label?: string; rational: Rational | null }> = [
  { value: "none", rational: null },
  { label: "23.976 fps (24000/1001)", value: "24000/1001", rational: { num: 24000, den: 1001 } },
  { label: "24.000 fps (24/1)", value: "24/1", rational: { num: 24, den: 1 } },
  { label: "25.000 fps PAL (25/1)", value: "25/1", rational: { num: 25, den: 1 } },
  { label: "29.970 fps (30000/1001)", value: "30000/1001", rational: { num: 30000, den: 1001 } },
  { label: "30.000 fps (30/1)", value: "30/1", rational: { num: 30, den: 1 } },
  { label: "48.000 fps (48/1)", value: "48/1", rational: { num: 48, den: 1 } },
  { label: "50.000 fps (50/1)", value: "50/1", rational: { num: 50, den: 1 } },
  { label: "59.940 fps (60000/1001)", value: "60000/1001", rational: { num: 60000, den: 1001 } },
  { label: "60.000 fps (60/1)", value: "60/1", rational: { num: 60, den: 1 } },
  { label: "120.000 fps (120/1)", value: "120/1", rational: { num: 120, den: 1 } },
];

type ActionSelectValue =
  | "copy"
  | "drop"
  | "advanced_hdr"
  | "transcode_video"
  | "transcode_audio"
  | "extract_audio_core"
  | "ocr_subtitle";

function actionToSelectValue(action: NormalizedTrackAction): ActionSelectValue {
  if (action.op === "process_hdr") {
    return "advanced_hdr";
  }
  return action.op;
}

function buildDefaultAction(
  val: ActionSelectValue,
  track: Track,
  hardware?: HardwareCapabilities | null,
  hasDynamicHdr?: boolean
): NormalizedTrackAction {
  switch (val) {
    case "copy":
      return { op: "copy" };
    case "drop":
      return { op: "drop" };
    case "advanced_hdr": {
      if (track.details.type === "video") {
        const dv = track.details.hdr.dolby_vision;
        if (dv && dv.profile === "profile7") {
          return {
            op: "process_hdr",
            mode: "advanced",
            dolby_vision: {
              dv_op: "convert_profile",
              target_profile: "profile81_lossless",
              crop_rpu: true,
              explicit_crop: null,
            },
            hdr10_plus: { hdr10p_op: "keep" },
          };
        }
        if (!dv && track.details.hdr.has_hdr10_plus) {
          return {
            op: "process_hdr",
            mode: "advanced",
            dolby_vision: { dv_op: "keep" },
            hdr10_plus: {
              hdr10p_op: "convert_to_dv81",
              peak_source: "histogram",
              drop_hdr10_plus_after: false,
            },
          };
        }
      }
      return {
        op: "process_hdr",
        mode: "advanced",
        dolby_vision: { dv_op: "keep" },
        hdr10_plus: { hdr10p_op: "keep" },
      };
    }
    case "transcode_video": {
      const requireDynamicHdr = Boolean(hasDynamicHdr);
      const { backend, gpuDeviceId } = getPreferredEncoderForWorkload(
        hardware,
        "hevc",
        10,
        requireDynamicHdr
      );
      return {
        op: "transcode_video",
        backend,
        codec: "hevc",
        gpu_device_id: gpuDeviceId,
        rate_control: { type: "constant_quality", value: 20 },
        preset: getDefaultPresetForBackend(backend),
        bit_depth: 10,
        hdr_mode: requireDynamicHdr ? "preserve_dynamic_hdr" : "hdr10_only",
        crop: { mode: "auto_hw" },
        resize: null,
        target_fps: null,
        fps_mode: "keep_duration",
        preserve_audio_pitch: true,
      };
    }
    case "transcode_audio":
      return {
        op: "transcode_audio",
        target_codec: "eac3",
        bitrate_kbps: 1536,
        channels: null,
        sample_rate_hz: null,
        speed_conversion: null,
      };
    case "extract_audio_core":
      return { op: "extract_audio_core" };
    case "ocr_subtitle":
      return {
        op: "ocr_subtitle",
        target_format: "srt",
        language: normalizeOcrLanguageCode(track.language) || null,
        fix_common_errors: true,
        engine: "paddle_ocr",
        tesseract: defaultTesseractOcrParams(),
        paddle: defaultPaddleOcrParams(),
        vision_llm: defaultVisionLlmOcrParams(),
        auto_detect_assa_alignment: false,
      };
  }
}

function formatChapterTimestamp(ms: number): string {
  const totalSec = Math.floor(ms / 1000);
  const remMs = ms % 1000;
  const h = Math.floor(totalSec / 3600);
  const m = Math.floor((totalSec % 3600) / 60);
  const s = totalSec % 60;
  return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}.${String(remMs).padStart(3, "0")}`;
}

export const TrackPropertiesPanel: React.FC<TrackPropertiesPanelProps> = React.memo(({
  outputMode,
  targetContainer,
  mp4DvMuxer,
  mp4Faststart,
  onChangeMp4DvMuxer,
  onChangeMp4Faststart,
  selectedRow,
  selectedSidecar,
  sources,
  hardware,
  isBusy,
  onUpdateRow,
  onUpdateSidecar,
  onDetectCrop,
  visionLlmStatus,
  visionLlmInstalling,
  visionLlmProgress,
  onInstallVisionLlm,
  onCancelVisionLlmInstall,
}) => {
  const { t, localeMeta, formatTrackKind } = useI18n();
  const [openSections, setOpenSections] = useState<Record<string, boolean>>({
    general: true,
    flags: true,
    timing: true,
    hdr: true,
    mp4_output: true,
    video_enc: true,
    audio_enc: true,
    sub_ocr: true,
    ocr_model_params: true,
    chapters_list: true,
    source_info: true,
  });
  const [felCheckBusy, setFelCheckBusy] = useState(false);
  const [felCheckResult, setFelCheckResult] = useState<DvFelAnalysis | null>(null);
  const [felCheckError, setFelCheckError] = useState<string | null>(null);
  const [gpuFpsCustomUid, setGpuFpsCustomUid] = useState<string | null>(null);
  const [gpuFpsCustomText, setGpuFpsCustomText] = useState<string>("");

  const ocrLanguages = useMemo(
    () => getLocalizedOcrLanguages(localeMeta.bcp47),
    [localeMeta.bcp47]
  );

  const toggle = (key: string) =>
    setOpenSections((prev) => ({ ...prev, [key]: !prev[key] }));

  if (outputMode === "demux" && selectedSidecar) {
    const { parentRow, sidecar } = selectedSidecar;
    const titleLabel =
      sidecar.sidecarType === "dv_rpu"
        ? t("demux.sidecar.rpuTitle")
        : sidecar.sidecarType === "dv_bl"
          ? t("demux.sidecar.blTitle")
          : sidecar.sidecarType === "dv_el"
            ? t("demux.sidecar.elTitle")
            : t("demux.sidecar.hdr10pTitle");
    const updateSc = (updater: (prev: DemuxSidecarRowState) => DemuxSidecarRowState) =>
      onUpdateSidecar(parentRow.uid, sidecar.uid, updater);
    return (
      <div className="properties-col">
        <div className="panel-header">
          <span>
            {titleLabel} (#{parentRow.track.index})
          </span>
        </div>
        <div className="properties-scroll">
          <div className="prop-section">
            <div className="prop-section-toggle">{t("prop.section.general")}</div>
            <div className="prop-section-body">
              <label className="prop-inline">
                <input
                  type="checkbox"
                  checked={sidecar.enabled}
                  onChange={(e) => updateSc((sc) => ({ ...sc, enabled: e.target.checked }))}
                />
                <span>{t("demux.sidecar.includeToggle")}</span>
              </label>

              {sidecar.sidecarType === "dv_rpu" && (
                <>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={sidecar.convertTo81}
                      onChange={(e) =>
                        updateSc((sc) => ({ ...sc, convertTo81: e.target.checked }))
                      }
                    />
                    <span>{t("prop.convertRpuTo81")}</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={sidecar.cropRpu}
                      onChange={(e) => updateSc((sc) => ({ ...sc, cropRpu: e.target.checked }))}
                    />
                    <span>{t("prop.zeroCropL5")}</span>
                  </label>
                </>
              )}

              <div className="prop-row">
                <label className="prop-label">{t("prop.demuxFileName")}</label>
                <input
                  type="text"
                  value={sidecar.filenameOverride ?? ""}
                  placeholder={t("prop.automaticPlaceholder")}
                  onChange={(e) =>
                    updateSc((sc) => ({
                      ...sc,
                      filenameOverride: e.target.value ? e.target.value : null,
                    }))
                  }
                />
              </div>

              <div style={{ color: "var(--text-secondary)", fontSize: 11.5, marginTop: 4 }}>
                {t("demux.sidecar.independentPipeNote")}
              </div>
            </div>
          </div>
        </div>
      </div>
    );
  }

  if (!selectedRow) {
    return (
      <div className="properties-col">
        <div className="panel-header">
          <span>{t("prop.emptyHeader")}</span>
        </div>
        <div className="empty-drop-hint">{t("prop.emptyHint")}</div>
      </div>
    );
  }

  const { track, operation } = selectedRow;
  const action = operation.action;

  const updateOperation = (patch: Partial<NormalizedTrackOperation>) => {
    onUpdateRow(selectedRow.uid, (row) => {
      const nextOp: NormalizedTrackOperation = { ...row.operation, ...patch };
      return {
        ...row,
        operation: nextOp,
        lastActiveAction:
          nextOp.action.op !== "drop" ? nextOp.action : row.lastActiveAction,
      };
    });
  };

  const updateAction = (nextAction: NormalizedTrackAction) => {
    updateOperation({ action: nextAction });
  };

  const cycleTriBool = (current: boolean | null | undefined, orig: boolean): boolean | null => {
    if (current == null) return !orig;
    if (current === !orig) return orig;
    return null;
  };

  const renderFlagChip = (
    key: string,
    label: string,
    orig: boolean,
    overrideVal: boolean | null | undefined,
    onCycle: (next: boolean | null) => void
  ) => {
    const stateClass =
      overrideVal === true
        ? "is-yes"
        : overrideVal === false
          ? "is-no"
          : orig
            ? "is-orig-on"
            : "";
    const stateText =
      overrideVal === true
        ? t("common.yes")
        : overrideVal === false
          ? t("common.no")
          : orig
            ? `${t("common.yes")}*`
            : `${t("common.no")}*`;
    return (
      <button
        key={key}
        type="button"
        className={`flag-chip ${stateClass}`}
        onClick={() => onCycle(cycleTriBool(overrideVal, orig))}
        title={t("prop.flag.cycleTooltip", {
          label,
          orig: orig ? t("common.yes") : t("common.no"),
        })}
      >
        <span className="flag-chip-label">{label}</span>
        <span className="flag-chip-state">{stateText}</span>
      </button>
    );
  };

  const fpsSelectValue = (() => {
    if (!operation.frame_rate_override) return "none";
    const key = `${operation.frame_rate_override.num}/${operation.frame_rate_override.den}`;
    return FPS_PRESETS.some((p) => p.value === key) ? key : "custom";
  })();

  const handleAutoCrop = async () => {
    const res = await onDetectCrop(selectedRow.sourceInputIndex);
    if (!res) return;
    if (action.op === "process_hdr") {
      const pair = toAdvancedHdrPair(action);
      if (pair.dolby_vision.dv_op === "convert_profile" || pair.dolby_vision.dv_op === "inject_rpu") {
        updateAction({
          op: "process_hdr",
          mode: "advanced",
          dolby_vision: {
            ...pair.dolby_vision,
            crop_rpu: true,
            explicit_crop: res.crop,
          },
          hdr10_plus: pair.hdr10_plus,
        });
      } else if (pair.dolby_vision.dv_op === "bake_dv7_fel_to81") {
        updateAction({
          op: "process_hdr",
          mode: "advanced",
          dolby_vision: {
            ...pair.dolby_vision,
            crop: { mode: "manual", ...res.crop },
          },
          hdr10_plus: pair.hdr10_plus,
        });
      }
    } else if (action.op === "transcode_video") {
      updateAction({
        ...action,
        crop: { mode: "manual", ...res.crop },
      });
    }
  };

  return (
    <div className="properties-col">
      <div className="panel-header">
        <span>
          {t("prop.header", {
            index: track.index,
            kind: formatTrackKind(track.kind).toUpperCase(),
            codec: track.codec_name,
          })}
        </span>
      </div>

      <div className="properties-scroll">
        {/* Section 1: General options */}
        <div className="prop-section">
          <button className="prop-section-toggle" onClick={() => toggle("general")}>
            {openSections.general ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
            <span>{t("prop.section.general")}</span>
          </button>
          {openSections.general && (
            <div className="prop-section-body">
              <div className="prop-row">
                <label className="prop-label">{t("prop.trackAction")}</label>
                <select
                  value={actionToSelectValue(action)}
                  onChange={(e) => {
                    const hasDynHdr =
                      track.details.type === "video" &&
                      (Boolean(track.details.hdr.dolby_vision) ||
                        track.details.hdr.has_hdr10_plus);
                    updateAction(
                      buildDefaultAction(
                        e.target.value as ActionSelectValue,
                        track,
                        hardware,
                        hasDynHdr
                      )
                    );
                  }}
                >
                  <option value="copy">{t("prop.action.copy")}</option>
                  <option value="drop">{t("prop.action.drop")}</option>
                  {track.kind === "video" && (
                    <>
                      <option value="advanced_hdr">{t("prop.action.advancedHdr")}</option>
                      <option value="transcode_video">{t("prop.action.transcodeVideo")}</option>
                    </>
                  )}
                  {track.kind === "audio" && (
                    <>
                      <option value="transcode_audio">{t("prop.action.transcodeAudio")}</option>
                      {(hasExtractableAudioCore(track) || action.op === "extract_audio_core") && (
                        <option value="extract_audio_core">
                          {t("prop.action.extractAudioCore")}
                        </option>
                      )}
                    </>
                  )}
                  {track.kind === "subtitle" && (
                    <option value="ocr_subtitle">{t("prop.action.ocrSubtitle")}</option>
                  )}
                </select>
              </div>

              {track.kind !== "attachment" && (
                <>
                  <div className="prop-row">
                    <label className="prop-label">{t("prop.trackName")}</label>
                    <input
                      type="text"
                      value={operation.override_title ?? ""}
                      placeholder={track.title ?? t("prop.originalPlaceholder")}
                      onChange={(e) =>
                        updateOperation({
                          override_title: e.target.value ? e.target.value : null,
                        })
                      }
                    />
                  </div>

                  <div className="prop-row">
                    <label className="prop-label">{t("prop.languageBcp47")}</label>
                    <ThemedCombobox
                      value={operation.override_language ?? ""}
                      placeholder={track.language ?? t("prop.noChangePlaceholder")}
                      clearLabel={track.language ?? t("prop.noChangePlaceholder")}
                      options={BCP47_LANGUAGE_OPTIONS}
                      onChange={(next) =>
                        updateOperation({
                          override_language: next.trim() ? next : null,
                        })
                      }
                    />
                  </div>
                </>
              )}

              <div className="prop-row">
                <label className="prop-label">{t("prop.demuxFileName")}</label>
                <input
                  type="text"
                  value={operation.demux_filename_override ?? ""}
                  placeholder={t("prop.automaticPlaceholder")}
                  onChange={(e) =>
                    updateOperation({
                      demux_filename_override: e.target.value ? e.target.value : null,
                    })
                  }
                />
              </div>
            </div>
          )}
        </div>

        {/* Section 1b: RFC 9559 Matroska v4 Track Flags */}
        {track.kind !== "chapters" && track.kind !== "attachment" && (() => {
          const sf = operation.set_flags ?? {};
          const hasAnyFlagOverride =
            operation.set_default != null ||
            operation.set_forced != null ||
            sf.commentary != null ||
            sf.hearing_impaired != null ||
            sf.visual_impaired != null ||
            sf.text_descriptions != null ||
            sf.original != null ||
            sf.enabled != null;

          const patchRfcFlag = (
            field: keyof NonNullable<NormalizedTrackOperation["set_flags"]>,
            next: boolean | null
          ) => {
            const nextFlags = { ...(operation.set_flags ?? {}) };
            if (next === null) {
              delete nextFlags[field];
            } else {
              nextFlags[field] = next;
            }
            updateOperation({ set_flags: nextFlags });
          };

          return (
            <div className="prop-section">
              <button className="prop-section-toggle" onClick={() => toggle("flags")}>
                {openSections.flags ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                <span>{t("prop.section.flags")}</span>
                {hasAnyFlagOverride && (
                  <span
                    className="flag-reset-link"
                    title={t("prop.flag.resetTooltip")}
                    onClick={(e) => {
                      e.stopPropagation();
                      updateOperation({
                        set_default: null,
                        set_forced: null,
                        set_flags: {},
                      });
                    }}
                  >
                    <RotateCcw size={11} />
                  </span>
                )}
              </button>
              {openSections.flags && (
                <div className="prop-section-body">
                  <div className="flags-grid">
                    {renderFlagChip("default", t("prop.flag.default"), track.is_default, operation.set_default, (n) =>
                      updateOperation({ set_default: n })
                    )}
                    {renderFlagChip("forced", t("prop.flag.forced"), track.is_forced, operation.set_forced, (n) =>
                      updateOperation({ set_forced: n })
                    )}
                    {renderFlagChip(
                      "commentary",
                      t("prop.flag.commentary"),
                      Boolean(track.flags?.commentary),
                      sf.commentary,
                      (n) => patchRfcFlag("commentary", n)
                    )}
                    {renderFlagChip(
                      "hearing_impaired",
                      t("prop.flag.hearingImpaired"),
                      Boolean(track.flags?.hearing_impaired),
                      sf.hearing_impaired,
                      (n) => patchRfcFlag("hearing_impaired", n)
                    )}
                    {renderFlagChip(
                      "visual_impaired",
                      t("prop.flag.visualImpaired"),
                      Boolean(track.flags?.visual_impaired),
                      sf.visual_impaired,
                      (n) => patchRfcFlag("visual_impaired", n)
                    )}
                    {renderFlagChip(
                      "text_descriptions",
                      t("prop.flag.textDescriptions"),
                      Boolean(track.flags?.text_descriptions),
                      sf.text_descriptions,
                      (n) => patchRfcFlag("text_descriptions", n)
                    )}
                    {renderFlagChip(
                      "original",
                      t("prop.flag.original"),
                      Boolean(track.flags?.original),
                      sf.original,
                      (n) => patchRfcFlag("original", n)
                    )}
                    {renderFlagChip(
                      "enabled",
                      t("prop.flag.enabled"),
                      track.flags?.enabled ?? true,
                      sf.enabled,
                      (n) => patchRfcFlag("enabled", n)
                    )}
                  </div>
                  <div className="flag-grid-hint">{t("prop.flag.legendHint")}</div>
                </div>
              )}
            </div>
          );
        })()}

        {/* Section 2: Timestamps and default duration */}
        {track.kind !== "attachment" && (
        <div className="prop-section">
          <button className="prop-section-toggle" onClick={() => toggle("timing")}>
            {openSections.timing ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
            <span>{t("prop.section.timing")}</span>
          </button>
          {openSections.timing && (
            <div className="prop-section-body">
              <div className="prop-row">
                <label className="prop-label">{t("prop.delayMs")}</label>
                <input
                  type="number"
                  value={operation.delay_ms_override ?? ""}
                  placeholder={`${track.delay_ms}`}
                  onChange={(e) =>
                    updateOperation({
                      delay_ms_override:
                        e.target.value === "" ? null : Number.parseInt(e.target.value, 10) || 0,
                    })
                  }
                />
              </div>

              {track.kind === "video" && (
                <>
                  <div className="prop-row">
                    <label className="prop-label">{t("prop.fpsOverride")}</label>
                    <select
                      value={fpsSelectValue}
                      disabled={action.op === "transcode_video" && action.target_fps != null}
                      title={
                        action.op === "transcode_video" && action.target_fps != null
                          ? t("prop.fpsOverrideControlledByGpu")
                          : undefined
                      }
                      onChange={(e) => {
                        const val = e.target.value;
                        if (val === "custom") {
                          updateOperation({
                            frame_rate_override: operation.frame_rate_override ?? {
                              num: 24000,
                              den: 1001,
                            },
                          });
                        } else {
                          const found = FPS_PRESETS.find((p) => p.value === val);
                          updateOperation({ frame_rate_override: found?.rational ?? null });
                        }
                      }}
                    >
                      {FPS_PRESETS.map((p) => (
                        <option key={p.value} value={p.value}>
                          {p.value === "none" ? t("prop.noChangePlaceholder") : p.label}
                        </option>
                      ))}
                      <option value="custom">{t("prop.fpsCustom")}</option>
                    </select>
                  </div>

                  {operation.frame_rate_override && (
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.fpsFraction")}</label>
                      <div className="prop-inline">
                        <input
                          type="number"
                          min={1}
                          style={{ flex: 1, minWidth: 0 }}
                          value={operation.frame_rate_override.num}
                          onChange={(e) =>
                            updateOperation({
                              frame_rate_override: {
                                num: Math.max(1, Number.parseInt(e.target.value, 10) || 1),
                                den: operation.frame_rate_override?.den ?? 1,
                              },
                            })
                          }
                        />
                        <span>/</span>
                        <input
                          type="number"
                          min={1}
                          style={{ flex: 1, minWidth: 0 }}
                          value={operation.frame_rate_override.den}
                          onChange={(e) =>
                            updateOperation({
                              frame_rate_override: {
                                num: operation.frame_rate_override?.num ?? 24000,
                                den: Math.max(1, Number.parseInt(e.target.value, 10) || 1),
                              },
                            })
                          }
                        />
                      </div>
                    </div>
                  )}
                </>
              )}
            </div>
          )}
        </div>
        )}

        {/* Section: MP4 / MOV Output Options (shown contextually on video tracks) */}
        {outputMode === "mux" &&
          (targetContainer === "mp4" || targetContainer === "mov") &&
          track.kind === "video" &&
          (() => {
            const hasSourceDv =
              track.details.type === "video" && Boolean(track.details.hdr.dolby_vision);
            const videoProducesDv =
              action.op !== "drop" &&
              (action.op === "process_hdr"
                ? (() => {
                    const pair = toAdvancedHdrPair(action);
                    if (pair.hdr10_plus.hdr10p_op === "convert_to_dv81") return true;
                    switch (pair.dolby_vision.dv_op) {
                      case "convert_profile":
                      case "bake_dv7_fel_to81":
                      case "inject_rpu":
                      case "mux_external_el":
                        return true;
                      case "strip":
                        return false;
                      default:
                        return hasSourceDv;
                    }
                  })()
                : action.op === "transcode_video"
                  ? action.hdr_mode === "preserve_dynamic_hdr" &&
                    action.codec === "hevc" &&
                    hasSourceDv
                  : hasSourceDv);
            return (
              <div className="prop-section">
                <button className="prop-section-toggle" onClick={() => toggle("mp4_output")}>
                  {openSections.mp4_output ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                  <span>
                    {targetContainer === "mp4"
                      ? t("prop.section.mp4Output")
                      : t("prop.section.movOutput")}
                  </span>
                </button>
                {openSections.mp4_output && (
                  <div className="prop-section-body">
                    {targetContainer === "mp4" && videoProducesDv && (
                      <div className="prop-row" title={t("mux.mp4DvMuxerTooltip")}>
                        <label className="prop-label">{t("mux.mp4DvMuxer")}</label>
                        <select
                          value={mp4DvMuxer}
                          onChange={(e) =>
                            onChangeMp4DvMuxer(e.target.value as Mp4DvMuxerMode)
                          }
                        >
                          <option value="mp4_box">{t("mux.mp4DvMuxer.mp4Box")}</option>
                          <option value="ffmpeg_fast_remux">
                            {t("mux.mp4DvMuxer.ffmpegFastRemux")}
                          </option>
                        </select>
                      </div>
                    )}
                    <label className="prop-inline" title={t("mux.mp4FaststartTooltip")}>
                      <input
                        type="checkbox"
                        checked={mp4Faststart}
                        onChange={(e) => onChangeMp4Faststart(e.target.checked)}
                      />
                      <span>{t("mux.mp4Faststart")}</span>
                    </label>
                  </div>
                )}
              </div>
            );
          })()}

        {/* Section 3: Advanced DV & HDR options (composable Dolby Vision + HDR10+) */}
        {action.op === "process_hdr" && (() => {
          const { dolby_vision: dv, hdr10_plus: h10p } = toAdvancedHdrPair(action);
          const updateAdvanced = (
            nextDv: DvProcessingMode,
            nextH10p: Hdr10PlusProcessingMode
          ) => {
            updateAction({
              op: "process_hdr",
              mode: "advanced",
              dolby_vision: nextDv,
              hdr10_plus: nextH10p,
            });
          };
          const dvSelectVal =
            dv.dv_op === "bake_dv7_fel_to81" ? "convert_profile" : dv.dv_op;
          const convertProfileVal =
            dv.dv_op === "bake_dv7_fel_to81"
              ? "bake_dv7_fel_to81"
              : dv.dv_op === "convert_profile"
                ? dv.target_profile ?? "profile81_lossless"
                : "profile81_lossless";
          const h10pIsConvertingToDv = h10p.hdr10p_op === "convert_to_dv81";
          const defaultRpuIdx = Math.max(
            0,
            sources.findIndex((s) => s.graph.container === "dolby_vision_rpu")
          );
          const defaultJsonIdx = Math.max(
            0,
            sources.findIndex((s) => s.graph.container === "hdr10_plus_json")
          );
          const defaultElIdx = Math.max(
            0,
            sources.findIndex(
              (s, idx) =>
                idx !== selectedRow.sourceInputIndex &&
                (s.graph.container === "raw_hevc" ||
                  s.graph.tracks.some((tr) => tr.kind === "video"))
            )
          );
          const renderCropControls = (
            cropRpu: boolean,
            explicitCrop: { top: number; bottom: number; left: number; right: number } | null | undefined,
            onPatch: (patch: {
              crop_rpu?: boolean;
              explicit_crop?: { top: number; bottom: number; left: number; right: number } | null;
            }) => void
          ) => (
            <>
              <label className="prop-inline">
                <input
                  type="checkbox"
                  checked={cropRpu}
                  onChange={(e) => onPatch({ crop_rpu: e.target.checked })}
                />
                <span>{t("prop.cropRpuL5")}</span>
              </label>

              <div className="prop-inline" style={{ justifyContent: "space-between" }}>
                <label className="prop-inline">
                  <input
                    type="checkbox"
                    checked={explicitCrop != null}
                    onChange={(e) =>
                      onPatch({
                        explicit_crop: e.target.checked
                          ? { top: 0, bottom: 0, left: 0, right: 0 }
                          : null,
                      })
                    }
                  />
                  <span>{t("prop.explicitCropL5")}</span>
                </label>
                <button
                  className="btn btn-sm"
                  disabled={isBusy}
                  onClick={handleAutoCrop}
                  title={t("prop.detectBlackBarsTooltip")}
                >
                  <Scan size={13} />
                  <span>{t("prop.detectBlackBarsCuda")}</span>
                </button>
              </div>

              {explicitCrop && (
                <div className="prop-grid-4">
                  {(["top", "bottom", "left", "right"] as const).map((side) => (
                    <div key={side}>
                      <div className="prop-label" style={{ marginBottom: 2 }}>
                        {side.toUpperCase()}
                      </div>
                      <input
                        type="number"
                        min={0}
                        style={{ width: "100%" }}
                        value={explicitCrop[side] ?? 0}
                        onChange={(e) =>
                          onPatch({
                            explicit_crop: {
                              ...explicitCrop,
                              [side]: Math.max(0, Number.parseInt(e.target.value, 10) || 0),
                            },
                          })
                        }
                      />
                    </div>
                  ))}
                </div>
              )}
            </>
          );

          return (
            <div className="prop-section">
              <button className="prop-section-toggle" onClick={() => toggle("hdr")}>
                {openSections.hdr ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                <span>{t("prop.section.hdr")}</span>
              </button>
              {openSections.hdr && (
                <div className="prop-section-body">
                  {/* Sub-group A: Dolby Vision */}
                  <div className={`hdr-subgroup ${h10pIsConvertingToDv ? "is-disabled" : ""}`}>
                    <div className="hdr-subgroup-title">{t("prop.hdr.dvGroupTitle")}</div>
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.hdr.dvAction")}</label>
                      <select
                        value={dvSelectVal}
                        disabled={h10pIsConvertingToDv}
                        onChange={(e) => {
                          const mode = e.target.value;
                          let nextDv: DvProcessingMode;
                          switch (mode) {
                            case "strip":
                              nextDv = { dv_op: "strip" };
                              break;
                            case "convert_profile":
                              nextDv = {
                                dv_op: "convert_profile",
                                target_profile: "profile81_lossless",
                                crop_rpu: true,
                                explicit_crop: null,
                              };
                              break;
                            case "inject_rpu":
                              nextDv = {
                                dv_op: "inject_rpu",
                                rpu_input_index: sources.length > 1 ? defaultRpuIdx || 1 : 0,
                                crop_rpu: true,
                                explicit_crop: null,
                              };
                              break;
                            case "mux_external_el":
                              nextDv = {
                                dv_op: "mux_external_el",
                                el_input_index: sources.length > 1 ? defaultElIdx || 1 : 0,
                                discard_el: false,
                              };
                              break;
                            default:
                              nextDv = { dv_op: "keep" };
                              break;
                          }
                          updateAdvanced(nextDv, h10p);
                        }}
                      >
                        <option value="keep">{t("prop.hdr.keepOriginal")}</option>
                        <option value="strip">{t("prop.hdr.dvStrip")}</option>
                        <option value="convert_profile">{t("prop.hdr.dvConvert")}</option>
                        <option value="inject_rpu">{t("prop.action.injectRpu")}</option>
                        <option value="mux_external_el">{t("prop.hdr.dvMuxEl")}</option>
                      </select>
                    </div>

                    {h10pIsConvertingToDv && (
                      <div style={{ fontSize: 11, color: "var(--text-muted)" }}>
                        {t("prop.hdr.dvLockedByHdr10p")}
                      </div>
                    )}

                    {(dv.dv_op === "convert_profile" || dv.dv_op === "bake_dv7_fel_to81") && (
                      <>
                        <div className="prop-row">
                          <label className="prop-label">{t("prop.hdr.targetProfile")}</label>
                          <select
                            value={convertProfileVal}
                            onChange={(e) => {
                              const target = e.target.value;
                              if (target === "bake_dv7_fel_to81") {
                                const { backend, gpuDeviceId } =
                                  getPreferredFelBakeBackend(hardware);
                                updateAdvanced(
                                  {
                                    dv_op: "bake_dv7_fel_to81",
                                    backend,
                                    gpu_device_id: gpuDeviceId,
                                    quality: 18,
                                    preset: getDefaultFelBakePreset(backend),
                                    crop: { mode: "auto_hw" },
                                    use_vs_resizer: true,
                                  },
                                  h10p
                                );
                              } else {
                                updateAdvanced(
                                  {
                                    dv_op: "convert_profile",
                                    target_profile: target as DvConvertTargetProfile,
                                    crop_rpu:
                                      dv.dv_op === "convert_profile" ? Boolean(dv.crop_rpu) : true,
                                    explicit_crop:
                                      dv.dv_op === "convert_profile"
                                        ? dv.explicit_crop ?? null
                                        : null,
                                  },
                                  h10p
                                );
                              }
                            }}
                          >
                            <option value="profile81_lossless">
                              {t("prop.hdr.profile81Lossless")}
                            </option>
                            <option value="bake_dv7_fel_to81">
                              {t("prop.hdr.profile81BakeFel")}
                            </option>
                            <option value="profile81_preserve_mapping">
                              {t("prop.hdr.profile81PreserveMap")}
                            </option>
                            <option value="profile7_mel">{t("prop.hdr.profile7Mel")}</option>
                            <option value="profile84_hlg">{t("prop.hdr.profile84Hlg")}</option>
                          </select>
                        </div>

                        {dv.dv_op === "convert_profile" && (
                          <>
                            {renderCropControls(
                              Boolean(dv.crop_rpu),
                              dv.explicit_crop,
                              (patch) => updateAdvanced({ ...dv, ...patch }, h10p)
                            )}

                            {convertProfileVal === "profile81_lossless" &&
                              track.details.type === "video" &&
                              track.details.hdr.dolby_vision?.profile === "profile7" && (
                                <div
                                  style={{
                                    display: "flex",
                                    flexDirection: "column",
                                    gap: 6,
                                    marginTop: 4,
                                  }}
                                >
                                  <button
                                    className="btn btn-sm"
                                    disabled={isBusy || felCheckBusy}
                                    onClick={async () => {
                                      const srcPath = sources[selectedRow.sourceInputIndex]?.path;
                                      if (!srcPath) return;
                                      setFelCheckBusy(true);
                                      setFelCheckError(null);
                                      try {
                                        const res = await ipcApi.inspectDvFel(
                                          srcPath,
                                          false,
                                          false
                                        );
                                        setFelCheckResult(res);
                                      } catch (err) {
                                        setFelCheckError(
                                          err instanceof Error ? err.message : String(err)
                                        );
                                      } finally {
                                        setFelCheckBusy(false);
                                      }
                                    }}
                                  >
                                    <ShieldAlert size={13} />
                                    <span>
                                      {felCheckBusy
                                        ? t("info.felChecking")
                                        : t("info.checkComplexFel")}
                                    </span>
                                  </button>
                                  {felCheckError && (
                                    <div className="alert-box warn">{felCheckError}</div>
                                  )}
                                  {felCheckResult &&
                                    felCheckResult.classification === "complex_fel" && (
                                      <div className="alert-box warn">
                                        <div style={{ fontSize: 12 }}>
                                          {felCheckResult.summary}
                                        </div>
                                        <button
                                          className="btn btn-sm btn-primary"
                                          style={{ marginTop: 6 }}
                                          onClick={() => {
                                            const { backend, gpuDeviceId } =
                                              getPreferredFelBakeBackend(hardware);
                                            updateAdvanced(
                                              {
                                                dv_op: "bake_dv7_fel_to81",
                                                backend,
                                                gpu_device_id: gpuDeviceId,
                                                quality: 18,
                                                preset: getDefaultFelBakePreset(backend),
                                                crop: { mode: "auto_hw" },
                                                use_vs_resizer: true,
                                              },
                                              h10p
                                            );
                                          }}
                                        >
                                          <span>{t("prop.fel.switchToBake")}</span>
                                        </button>
                                      </div>
                                    )}
                                  {felCheckResult &&
                                    felCheckResult.classification !== "complex_fel" && (
                                      <div className="alert-box ok" style={{ fontSize: 12 }}>
                                        {felCheckResult.summary}
                                      </div>
                                    )}
                                </div>
                              )}
                          </>
                        )}

                        {dv.dv_op === "bake_dv7_fel_to81" && (
                          <>
                            <div className="prop-row">
                              <label className="prop-label">{t("prop.fel.backend")}</label>
                                <select
                                  value={dv.backend}
                                  onChange={(e) => {
                                    const nextBe = e.target.value as FelBakeEncoderBackend;
                                    const matchingGpu =
                                      nextBe === "x265"
                                        ? null
                                        : hardware?.gpus?.find(
                                            (g) =>
                                              g.vendor ===
                                              (nextBe === "nv_enc_c"
                                                ? "nvidia"
                                                : nextBe === "qsv_enc_c"
                                                  ? "intel"
                                                  : "amd")
                                          )?.device_id ?? null;
                                    updateAdvanced(
                                      {
                                        ...dv,
                                        backend: nextBe,
                                        gpu_device_id: matchingGpu,
                                        preset: getDefaultFelBakePreset(nextBe),
                                        quality: clampQualityToRange(
                                          dv.quality,
                                          getFelQualityRange(nextBe)
                                        ),
                                      },
                                      h10p
                                    );
                                  }}
                                >
                                  {(() => {
                                    const avail = getAvailableFelBakeBackends(
                                      hardware,
                                      dv.backend
                                    );
                                    return (
                                      <>
                                        {avail.nvidia && (
                                          <option value="nv_enc_c">NVEncC64 (NVIDIA)</option>
                                        )}
                                        {avail.intel && (
                                          <option value="qsv_enc_c">QSVEncC64 (Intel)</option>
                                        )}
                                        {avail.amd && (
                                          <option value="vce_enc_c">VCEEncC64 (AMD)</option>
                                        )}
                                        <option value="x265">libx265 (CPU)</option>
                                      </>
                                    );
                                  })()}
                                </select>
                            </div>

                            {(() => {
                              const felRange = getFelQualityRange(dv.backend);
                              return (
                                <div className="prop-grid-2">
                                  <div className="prop-row">
                                    <label className="prop-label">
                                      {withRangeLabel(
                                        t("prop.fel.quality"),
                                        felRange.min,
                                        felRange.max
                                      )}
                                    </label>
                                    <ClampedNumberInput
                                      value={dv.quality}
                                      min={felRange.min}
                                      max={felRange.max}
                                      step={felRange.step}
                                      integer={felRange.integerOnly}
                                      fallback={felRange.defaultValue}
                                      onCommit={(next) =>
                                        updateAdvanced({ ...dv, quality: next }, h10p)
                                      }
                                    />
                                  </div>
                                  <div className="prop-row">
                                    <label className="prop-label">{t("prop.fel.preset")}</label>
                                    <select
                                      value={dv.preset ?? getDefaultFelBakePreset(dv.backend)}
                                      onChange={(e) =>
                                        updateAdvanced({ ...dv, preset: e.target.value }, h10p)
                                      }
                                    >
                                      {getFelBakePresets(dv.backend).map((p) => (
                                        <option key={p} value={p}>
                                          {p}
                                        </option>
                                      ))}
                                    </select>
                                  </div>
                                </div>
                              );
                            })()}

                            <div className="prop-row">
                              <label className="prop-label">{t("prop.blackBarCrop")}</label>
                              <div className="prop-inline">
                                <select
                                  style={{ flex: 1 }}
                                  value={dv.crop.mode === "auto_cuda" ? "auto_hw" : dv.crop.mode}
                                  onChange={(e) => {
                                    const m = e.target.value;
                                    updateAdvanced(
                                      {
                                        ...dv,
                                        crop:
                                          m === "manual"
                                            ? {
                                                mode: "manual",
                                                top: 0,
                                                bottom: 0,
                                                left: 0,
                                                right: 0,
                                              }
                                            : m === "auto_hw"
                                              ? { mode: "auto_hw" }
                                              : { mode: "none" },
                                      },
                                      h10p
                                    );
                                  }}
                                >
                                  <option value="none">{t("prop.crop.none")}</option>
                                  <option value="auto_hw">{t("prop.crop.autoHw")}</option>
                                  <option value="manual">{t("prop.crop.manual")}</option>
                                </select>
                                <button
                                  className="btn btn-sm"
                                  disabled={isBusy}
                                  onClick={handleAutoCrop}
                                  title={t("prop.detectBlackBarsTooltip")}
                                >
                                  <Scan size={13} />
                                </button>
                              </div>
                            </div>

                            {dv.crop.mode === "manual" && (
                              <div className="prop-grid-4">
                                {(["top", "bottom", "left", "right"] as const).map((side) => (
                                  <div key={side}>
                                    <div className="prop-label" style={{ marginBottom: 2 }}>
                                      {side.toUpperCase()}
                                    </div>
                                    <input
                                      type="number"
                                      min={0}
                                      style={{ width: "100%" }}
                                      value={dv.crop.mode === "manual" ? dv.crop[side] : 0}
                                      onChange={(e) => {
                                        if (dv.crop.mode !== "manual") return;
                                        updateAdvanced(
                                          {
                                            ...dv,
                                            crop: {
                                              ...dv.crop,
                                              [side]: Math.max(
                                                0,
                                                Number.parseInt(e.target.value, 10) || 0
                                              ),
                                            },
                                          },
                                          h10p
                                        );
                                      }}
                                    />
                                  </div>
                                ))}
                              </div>
                            )}

                            <label className="prop-inline">
                              <input
                                type="checkbox"
                                checked={dv.use_vs_resizer ?? true}
                                onChange={(e) =>
                                  updateAdvanced(
                                    { ...dv, use_vs_resizer: e.target.checked },
                                    h10p
                                  )
                                }
                              />
                              <span>{t("prop.fel.useVsResizer")}</span>
                            </label>
                          </>
                        )}
                      </>
                    )}

                    {dv.dv_op === "inject_rpu" && (
                      <>
                        <div className="prop-row">
                          <label className="prop-label">{t("prop.rpuSource")}</label>
                          <select
                            value={dv.rpu_input_index}
                            onChange={(e) =>
                              updateAdvanced(
                                {
                                  ...dv,
                                  rpu_input_index: Number.parseInt(e.target.value, 10) || 0,
                                },
                                h10p
                              )
                            }
                          >
                            {sources.map((s, idx) => (
                              <option key={s.uid} value={idx}>
                                #{idx} — {s.path.split(/[\\/]/).pop()}
                              </option>
                            ))}
                          </select>
                        </div>
                        {renderCropControls(
                          Boolean(dv.crop_rpu),
                          dv.explicit_crop,
                          (patch) => updateAdvanced({ ...dv, ...patch }, h10p)
                        )}
                      </>
                    )}

                    {dv.dv_op === "mux_external_el" && (
                      <>
                        <div className="prop-row">
                          <label className="prop-label">{t("prop.hdr.elSource")}</label>
                          <select
                            value={dv.el_input_index}
                            onChange={(e) =>
                              updateAdvanced(
                                {
                                  ...dv,
                                  el_input_index: Number.parseInt(e.target.value, 10) || 0,
                                },
                                h10p
                              )
                            }
                          >
                            {sources.map((s, idx) => (
                              <option key={s.uid} value={idx}>
                                #{idx} — {s.path.split(/[\\/]/).pop()}
                              </option>
                            ))}
                          </select>
                        </div>
                        <label className="prop-inline">
                          <input
                            type="checkbox"
                            checked={Boolean(dv.discard_el)}
                            onChange={(e) =>
                              updateAdvanced({ ...dv, discard_el: e.target.checked }, h10p)
                            }
                          />
                          <span>{t("prop.hdr.discardElRpuOnly")}</span>
                        </label>
                      </>
                    )}
                  </div>

                  {/* Sub-group B: HDR10+ */}
                  <div className="hdr-subgroup">
                    <div className="hdr-subgroup-title">{t("prop.hdr.hdr10pGroupTitle")}</div>
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.hdr.hdr10pAction")}</label>
                      <select
                        value={h10p.hdr10p_op}
                        onChange={(e) => {
                          const mode = e.target.value;
                          if (mode === "convert_to_dv81") {
                            updateAdvanced(
                              { dv_op: "keep" },
                              {
                                hdr10p_op: "convert_to_dv81",
                                peak_source: "histogram",
                                drop_hdr10_plus_after: false,
                              }
                            );
                          } else if (mode === "strip") {
                            updateAdvanced(dv, { hdr10p_op: "strip" });
                          } else if (mode === "inject_json") {
                            updateAdvanced(dv, {
                              hdr10p_op: "inject_json",
                              json_input_index: sources.length > 1 ? defaultJsonIdx || 1 : 0,
                            });
                          } else {
                            updateAdvanced(dv, { hdr10p_op: "keep" });
                          }
                        }}
                      >
                        <option value="keep">{t("prop.hdr.keepOriginal")}</option>
                        <option value="strip">{t("prop.hdr.hdr10pStrip")}</option>
                        <option value="inject_json">{t("prop.action.injectHdr10Plus")}</option>
                        <option value="convert_to_dv81">{t("prop.action.hdr10PlusToDv81")}</option>
                      </select>
                    </div>

                    {h10p.hdr10p_op === "inject_json" && (
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.hdr10PlusJsonSource")}</label>
                        <select
                          value={h10p.json_input_index}
                          onChange={(e) =>
                            updateAdvanced(dv, {
                              ...h10p,
                              json_input_index: Number.parseInt(e.target.value, 10) || 0,
                            })
                          }
                        >
                          {sources.map((s, idx) => (
                            <option key={s.uid} value={idx}>
                              #{idx} — {s.path.split(/[\\/]/).pop()}
                            </option>
                          ))}
                        </select>
                      </div>
                    )}

                    {h10p.hdr10p_op === "convert_to_dv81" && (
                      <>
                        <div className="prop-row">
                          <label className="prop-label">{t("prop.hdr.peakSource")}</label>
                          <select
                            value={h10p.peak_source ?? "histogram"}
                            onChange={(e) =>
                              updateAdvanced(dv, {
                                ...h10p,
                                peak_source: e.target.value as Hdr10PlusPeakSource,
                              })
                            }
                          >
                            <option value="histogram">{t("prop.hdr.peakHistogram")}</option>
                            <option value="histogram99">{t("prop.hdr.peakHistogram99")}</option>
                            <option value="max_scl">{t("prop.hdr.peakMaxScl")}</option>
                            <option value="max_scl_luminance">
                              {t("prop.hdr.peakMaxSclLum")}
                            </option>
                          </select>
                        </div>
                        <label className="prop-inline">
                          <input
                            type="checkbox"
                            checked={Boolean(h10p.drop_hdr10_plus_after)}
                            onChange={(e) =>
                              updateAdvanced(dv, {
                                ...h10p,
                                drop_hdr10_plus_after: e.target.checked,
                              })
                            }
                          />
                          <span>{t("prop.hdr.dropHdr10pAfter")}</span>
                        </label>
                      </>
                    )}
                  </div>

                  {/* Contextual notes */}
                  {dv.dv_op === "keep" && h10p.hdr10p_op === "keep" && (
                    <div style={{ color: "var(--text-muted)", fontSize: 11.5 }}>
                      {t("prop.hdr.noopHint")}
                    </div>
                  )}
                  {dv.dv_op !== "keep" && h10p.hdr10p_op === "strip" && (
                    <div style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                      {t("prop.hdr.combinedSinglePassNote")}
                    </div>
                  )}
                  {(dv.dv_op === "strip" ||
                    (dv.dv_op === "convert_profile" && !dv.explicit_crop) ||
                    (dv.dv_op === "keep" && h10p.hdr10p_op === "strip")) && (
                    <div style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                      {t("prop.losslessRamPipeNote")}
                    </div>
                  )}
                </div>
              )}
            </div>
          );
        })()}

        {/* Section 4: GPU Video Transcoding */}
        {action.op === "transcode_video" && (
          <div className="prop-section">
            <button className="prop-section-toggle" onClick={() => toggle("video_enc")}>
              {openSections.video_enc ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              <span>{t("prop.section.videoEnc")}</span>
            </button>
            {openSections.video_enc && (
              <div className="prop-section-body">
                <div className="prop-row">
                  <label className="prop-label">{t("prop.encoderBackend")}</label>
                  <select
                    value={action.backend}
                    onChange={(e) => {
                      const nextBackend = e.target.value as VideoEncoderBackend;
                      const nextVendor = getVendorForBackend(nextBackend);
                      const matchingGpu =
                        nextVendor == null
                          ? null
                          : hardware?.gpus?.find(
                              (g) => (g.vendor ?? "nvidia") === nextVendor
                            ) ?? null;
                      const nextCodec =
                        isCpuBackend(nextBackend) && action.codec === "av1"
                          ? "hevc"
                          : action.codec;
                      const nextRc =
                        action.rate_control.type === "constant_quality"
                          ? {
                              type: "constant_quality" as const,
                              value: clampQualityToRange(
                                action.rate_control.value,
                                getVideoQualityRange(nextBackend, nextCodec)
                              ),
                            }
                          : action.rate_control;
                      updateAction({
                        ...action,
                        backend: nextBackend,
                        codec: nextCodec,
                        preset: getDefaultPresetForBackend(nextBackend),
                        gpu_device_id: matchingGpu ? matchingGpu.device_id : null,
                        rate_control: nextRc,
                      });
                    }}
                  >
                    {(() => {
                      const groups = getAvailableVideoBackendGroups(hardware, action.backend);
                      return (
                        <>
                          {(groups.nvidia.nvencc || groups.nvidia.ffmpegNvenc) && (
                            <optgroup label="NVIDIA (GeForce / RTX / Quadro)">
                              {groups.nvidia.nvencc && (
                                <option value="nv_enc_c">{t("prop.nvenccRecommended")}</option>
                              )}
                              {groups.nvidia.ffmpegNvenc && (
                                <option value="ffmpeg_nvenc">
                                  FFmpeg NVENC
                                  {hardware &&
                                  !isFfmpegNvencAvailable(hardware) &&
                                  hardware.ffmpeg_nvenc_error
                                    ? " ⚠"
                                    : ""}
                                </option>
                              )}
                            </optgroup>
                          )}
                          {(groups.intel.qsvencc || groups.intel.ffmpegQsv) && (
                            <optgroup label="Intel (Arc / QuickSync)">
                              {groups.intel.qsvencc && (
                                <option value="qsv_enc_c">{t("prop.qsvenccRecommended")}</option>
                              )}
                              {groups.intel.ffmpegQsv && (
                                <option value="ffmpeg_qsv">FFmpeg QSV</option>
                              )}
                            </optgroup>
                          )}
                          {(groups.amd.vceencc || groups.amd.ffmpegAmf) && (
                            <optgroup label="AMD (Radeon / VCN)">
                              {groups.amd.vceencc && (
                                <option value="vce_enc_c">{t("prop.vceenccRecommended")}</option>
                              )}
                              {groups.amd.ffmpegAmf && (
                                <option value="ffmpeg_amf">FFmpeg AMF</option>
                              )}
                            </optgroup>
                          )}
                          <optgroup label={t("prop.cpuBackendGroup")}>
                            <option value="ffmpeg_cpu">{t("prop.ffmpegCpuHighQuality")}</option>
                          </optgroup>
                        </>
                      );
                    })()}
                  </select>
                </div>

                {action.backend === "ffmpeg_nvenc" &&
                  hardware &&
                  !isFfmpegNvencAvailable(hardware) && (
                    <div
                      className="alert-box warn"
                      style={{ display: "flex", flexDirection: "column", gap: 6 }}
                    >
                      <span>
                        {hardware.ffmpeg_nvenc_error ??
                          t("prop.ffmpegNvencIncompatibleFallback")}
                      </span>
                      {hardware.nvencc_available && (
                        <div>
                          <button
                            type="button"
                            className="btn btn-sm"
                            onClick={() => {
                              const matchingGpu = hardware.gpus?.find(
                                (g) => (g.vendor ?? "nvidia") === "nvidia"
                              );
                              const nextPreset =
                                action.preset && /^p[1-7]$/i.test(action.preset)
                                  ? action.preset.toUpperCase()
                                  : getDefaultPresetForBackend("nv_enc_c");
                              updateAction({
                                ...action,
                                backend: "nv_enc_c",
                                preset: nextPreset,
                                gpu_device_id:
                                  action.gpu_device_id ??
                                  matchingGpu?.device_id ??
                                  null,
                                rate_control:
                                  action.rate_control.type === "constant_quality"
                                    ? {
                                        type: "constant_quality",
                                        value: clampQualityToRange(
                                          action.rate_control.value,
                                          getVideoQualityRange("nv_enc_c", action.codec)
                                        ),
                                      }
                                    : action.rate_control,
                              });
                            }}
                          >
                            {t("prop.switchToNvencc")}
                          </button>
                        </div>
                      )}
                    </div>
                  )}

                {(() => {
                  const vendor = getVendorForBackend(action.backend);
                  if (!vendor) return null;
                  const vendorGpus = (hardware?.gpus ?? []).filter(
                    (g) => (g.vendor ?? "nvidia") === vendor
                  );
                  if (vendorGpus.length === 0) return null;
                  return (
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.gpuDevice")}</label>
                      <select
                        value={action.gpu_device_id ?? ""}
                        onChange={(e) => {
                          const raw = e.target.value;
                          updateAction({
                            ...action,
                            gpu_device_id: raw === "" ? null : Number.parseInt(raw, 10),
                          });
                        }}
                      >
                        <option value="">{t("prop.gpuDeviceAuto")}</option>
                        {vendorGpus.map((g) => (
                          <option key={`${vendor}-${g.device_id}`} value={g.device_id}>
                            #{g.device_id} {g.name}
                            {g.vram_mb ? ` (${g.vram_mb} MB)` : ""}
                          </option>
                        ))}
                      </select>
                    </div>
                  );
                })()}

                <div className="prop-row">
                  <label className="prop-label">{t("prop.targetCodec")}</label>
                  <select
                    value={action.codec}
                    onChange={(e) => {
                      const nextCodec = e.target.value as TargetVideoCodec;
                      const requireDyn = action.hdr_mode === "preserve_dynamic_hdr";
                      const curVendor = getVendorForBackend(action.backend);
                      const curGpu =
                        curVendor == null
                          ? undefined
                          : (hardware?.gpus ?? []).find(
                              (g) =>
                                (g.vendor ?? "nvidia") === curVendor &&
                                (action.gpu_device_id == null ||
                                  g.device_id === action.gpu_device_id)
                            );
                      if (
                        hardware &&
                        curVendor != null &&
                        curGpu &&
                        !gpuSupportsCodecEncode(curGpu, nextCodec, action.bit_depth)
                      ) {
                        const best = getPreferredEncoderForWorkload(
                          hardware,
                          nextCodec,
                          action.bit_depth,
                          requireDyn
                        );
                        const bestVendor = getVendorForBackend(best.backend);
                        const bestGpu =
                          bestVendor == null
                            ? undefined
                            : (hardware.gpus ?? []).find(
                                (g) =>
                                  (g.vendor ?? "nvidia") === bestVendor &&
                                  (best.gpuDeviceId == null ||
                                    g.device_id === best.gpuDeviceId)
                              );
                        if (
                          bestGpu &&
                          gpuSupportsCodecEncode(bestGpu, nextCodec, action.bit_depth)
                        ) {
                          updateAction({
                            ...action,
                            codec: nextCodec,
                            backend: best.backend,
                            gpu_device_id: best.gpuDeviceId,
                            preset: getDefaultPresetForBackend(best.backend),
                            rate_control:
                              action.rate_control.type === "constant_quality"
                                ? {
                                    type: "constant_quality",
                                    value: clampQualityToRange(
                                      action.rate_control.value,
                                      getVideoQualityRange(best.backend, nextCodec)
                                    ),
                                  }
                                : action.rate_control,
                          });
                          return;
                        }
                      }
                      updateAction({
                        ...action,
                        codec: nextCodec,
                        rate_control:
                          action.rate_control.type === "constant_quality"
                            ? {
                                type: "constant_quality",
                                value: clampQualityToRange(
                                  action.rate_control.value,
                                  getVideoQualityRange(action.backend, nextCodec)
                                ),
                              }
                            : action.rate_control,
                      });
                    }}
                  >
                    <option value="hevc">
                      {isCpuBackend(action.backend) ? "HEVC (H.265 — x265)" : "HEVC (H.265)"}
                    </option>
                    {(!isCpuBackend(action.backend) || action.codec === "av1") && (
                      <option value="av1">AV1</option>
                    )}
                    <option value="h264">
                      {isCpuBackend(action.backend) ? "H.264 (AVC — x264)" : "H.264 (AVC)"}
                    </option>
                  </select>
                </div>

                <div className="prop-row">
                  <label className="prop-label">{t("prop.colorDepth")}</label>
                  <select
                    value={action.bit_depth}
                    onChange={(e) =>
                      updateAction({ ...action, bit_depth: Number.parseInt(e.target.value, 10) })
                    }
                  >
                    <option value={10}>{t("prop.bit10Hdr")}</option>
                    <option value={8}>{t("prop.bit8")}</option>
                  </select>
                </div>

                <div className="prop-row">
                  <label className="prop-label">{t("prop.qualityPreset")}</label>
                  {(() => {
                    const presetsList = getPresetsForBackend(action.backend);
                    const defaultPreset = getDefaultPresetForBackend(action.backend);
                    const currentVal =
                      action.preset && presetsList.includes(action.preset)
                        ? action.preset
                        : defaultPreset;
                    const bestPreset = presetsList[presetsList.length - 1];
                    return (
                      <select
                        value={currentVal}
                        onChange={(e) => updateAction({ ...action, preset: e.target.value })}
                      >
                        {presetsList.map((p) => (
                          <option key={p} value={p}>
                            {p}{" "}
                            {p === defaultPreset
                              ? t("prop.recommendedTag")
                              : p === bestPreset
                                ? t("prop.maxQualityTag")
                                : ""}
                          </option>
                        ))}
                      </select>
                    );
                  })()}
                </div>

                <div className="prop-row">
                  <label className="prop-label">{t("prop.rateControl")}</label>
                  <select
                    value={action.rate_control.type}
                    onChange={(e) => {
                      const qRange = getVideoQualityRange(action.backend, action.codec);
                      updateAction({
                        ...action,
                        rate_control:
                          e.target.value === "constant_quality"
                            ? { type: "constant_quality", value: qRange.defaultValue }
                            : { type: "average_bitrate", kbps: 18000 },
                      });
                    }}
                  >
                    <option value="constant_quality">{t("prop.rc.cq")}</option>
                    <option value="average_bitrate">{t("prop.rc.abr")}</option>
                  </select>
                </div>

                {action.rate_control.type === "constant_quality" ? (
                  (() => {
                    const qRange = getVideoQualityRange(action.backend, action.codec);
                    const baseLabel = isCpuBackend(action.backend)
                      ? t("prop.crfValue")
                      : action.backend === "qsv_enc_c" || action.backend === "ffmpeg_qsv"
                        ? t("prop.qsvQuality")
                        : action.backend === "vce_enc_c" || action.backend === "ffmpeg_amf"
                          ? t("prop.cqpQuality")
                          : t("prop.qvbrValue");
                    return (
                      <div className="prop-row">
                        <label className="prop-label">
                          {withRangeLabel(baseLabel, qRange.min, qRange.max)}
                        </label>
                        <ClampedNumberInput
                          value={action.rate_control.value}
                          min={qRange.min}
                          max={qRange.max}
                          step={qRange.step}
                          integer={qRange.integerOnly}
                          fallback={qRange.defaultValue}
                          onCommit={(val) =>
                            updateAction({
                              ...action,
                              rate_control: { type: "constant_quality", value: val },
                            })
                          }
                        />
                      </div>
                    );
                  })()
                ) : (
                  <div className="prop-row">
                    <label className="prop-label">{t("prop.bitrateKbps")}</label>
                    <ClampedNumberInput
                      value={action.rate_control.kbps}
                      min={1}
                      step={1}
                      integer
                      fallback={18000}
                      onCommit={(val) =>
                        updateAction({
                          ...action,
                          rate_control: { type: "average_bitrate", kbps: val },
                        })
                      }
                    />
                  </div>
                )}

                <div className="prop-row">
                  <label className="prop-label">{t("prop.hdrManagement")}</label>
                  <select
                    value={action.hdr_mode}
                    onChange={(e) => {
                      const nextHdr = e.target.value as
                        | "preserve_dynamic_hdr"
                        | "hdr10_only"
                        | "sdr";
                      if (nextHdr === "preserve_dynamic_hdr" && hardware) {
                        const cpuHevc = isCpuBackend(action.backend) && action.codec === "hevc";
                        if (!cpuHevc) {
                          const curVendor = getVendorForBackend(action.backend);
                          const curGpu =
                            curVendor == null
                              ? undefined
                              : (hardware.gpus ?? []).find(
                                  (g) =>
                                    (g.vendor ?? "nvidia") === curVendor &&
                                    (action.gpu_device_id == null ||
                                      g.device_id === action.gpu_device_id)
                                );
                          const isStandalone =
                            action.backend === "nv_enc_c" ||
                            action.backend === "qsv_enc_c" ||
                            action.backend === "vce_enc_c";
                          if (
                            !isStandalone ||
                            (curGpu && !curGpu.supports_dynamic_hdr_encode)
                          ) {
                            const best = getPreferredEncoderForWorkload(
                              hardware,
                              action.codec,
                              action.bit_depth,
                              true
                            );
                            const bestStandalone =
                              best.backend === "nv_enc_c" ||
                              best.backend === "qsv_enc_c" ||
                              best.backend === "vce_enc_c";
                            if (bestStandalone) {
                              updateAction({
                                ...action,
                                hdr_mode: nextHdr,
                                backend: best.backend,
                                gpu_device_id: best.gpuDeviceId,
                                preset: getDefaultPresetForBackend(best.backend),
                                rate_control:
                                  action.rate_control.type === "constant_quality"
                                    ? {
                                        type: "constant_quality",
                                        value: clampQualityToRange(
                                          action.rate_control.value,
                                          getVideoQualityRange(best.backend, action.codec)
                                        ),
                                      }
                                    : action.rate_control,
                              });
                              return;
                            }
                          }
                        }
                      }
                      updateAction({
                        ...action,
                        hdr_mode: nextHdr,
                      });
                    }}
                  >
                    <option value="preserve_dynamic_hdr">{t("prop.hdr.preserveDynamic")}</option>
                    <option value="hdr10_only">{t("prop.hdr.hdr10Only")}</option>
                    <option value="sdr">{t("prop.hdr.sdr")}</option>
                  </select>
                </div>

                <div className="prop-row">
                  <label className="prop-label">{t("prop.blackBarCrop")}</label>
                  <select
                    value={action.crop.mode === "auto_cuda" ? "auto_hw" : action.crop.mode}
                    onChange={(e) => {
                      const m = e.target.value;
                      updateAction({
                        ...action,
                        crop:
                          m === "manual"
                            ? { mode: "manual", top: 0, bottom: 0, left: 0, right: 0 }
                            : m === "auto_hw" || m === "auto_cuda"
                              ? { mode: "auto_hw" }
                              : { mode: "none" },
                      });
                    }}
                  >
                    <option value="auto_hw">{t("prop.crop.autoHw")}</option>
                    <option value="none">{t("prop.crop.none")}</option>
                    <option value="manual">{t("prop.crop.manual")}</option>
                  </select>
                </div>

                <div style={{ display: "flex", justifyContent: "flex-end" }}>
                  <button className="btn btn-sm" disabled={isBusy} onClick={handleAutoCrop}>
                    <Scan size={13} />
                    <span>{t("prop.detectAndSetCudaCrop")}</span>
                  </button>
                </div>

                {action.crop.mode === "manual" && (
                  <div className="prop-grid-4">
                    {(["top", "bottom", "left", "right"] as const).map((side) => (
                      <div key={side}>
                        <div className="prop-label">{side.toUpperCase()}</div>
                        <input
                          type="number"
                          min={0}
                          style={{ width: "100%" }}
                          value={action.crop.mode === "manual" ? action.crop[side] : 0}
                          onChange={(e) => {
                            if (action.crop.mode !== "manual") return;
                            updateAction({
                              ...action,
                              crop: {
                                ...action.crop,
                                [side]: Math.max(0, Number.parseInt(e.target.value, 10) || 0),
                              },
                            });
                          }}
                        />
                      </div>
                    ))}
                  </div>
                )}

                <div className="prop-row">
                  <label className="prop-label">{t("prop.resizeWxH")}</label>
                  <div className="prop-inline">
                    <input
                      type="number"
                      min={0}
                      placeholder={t("prop.origPlaceholder")}
                      style={{ flex: 1, minWidth: 0 }}
                      value={action.resize?.[0] ?? ""}
                      onChange={(e) => {
                        const w = Number.parseInt(e.target.value, 10);
                        if (!w) {
                          updateAction({ ...action, resize: null });
                        } else {
                          updateAction({ ...action, resize: [w, action.resize?.[1] ?? 1080] });
                        }
                      }}
                    />
                    <span>×</span>
                    <input
                      type="number"
                      min={0}
                      placeholder={t("prop.origPlaceholder")}
                      style={{ flex: 1, minWidth: 0 }}
                      value={action.resize?.[1] ?? ""}
                      onChange={(e) => {
                        const h = Number.parseInt(e.target.value, 10);
                        if (!h) {
                          updateAction({ ...action, resize: null });
                        } else {
                          updateAction({ ...action, resize: [action.resize?.[0] ?? 1920, h] });
                        }
                      }}
                    />
                  </div>
                </div>

                {(() => {
                  const targetFps = action.target_fps ?? null;
                  const fpsMode: VideoFpsChangeMode = action.fps_mode ?? "keep_duration";
                  const targetKey = targetFps ? `${targetFps.num}/${targetFps.den}` : null;
                  const matchesPreset =
                    targetKey != null && FPS_PRESETS.some((p) => p.value === targetKey);
                  const isCustomActive =
                    gpuFpsCustomUid === selectedRow.uid ||
                    (targetFps != null && !matchesPreset);
                  const selectValue = isCustomActive
                    ? "custom"
                    : targetKey ?? "none";
                  const effectiveCustomInput =
                    gpuFpsCustomUid === selectedRow.uid
                      ? gpuFpsCustomText
                      : targetFps
                        ? targetFps.den === 1
                          ? `${targetFps.num}`
                          : `${targetFps.num}/${targetFps.den}`
                        : "";
                  const parsedCustom = isCustomActive
                    ? parseCustomFpsInput(effectiveCustomInput)
                    : null;
                  const sourceFps =
                    track.details.type === "video" &&
                    track.details.frame_rate &&
                    track.details.frame_rate.num > 0 &&
                    track.details.frame_rate.den > 0
                      ? track.details.frame_rate
                      : null;
                  const sourceDurationMs =
                    sources[selectedRow.sourceInputIndex]?.graph.duration_ms ?? null;

                  return (
                    <>
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.gpuTargetFps")}</label>
                        <select
                          value={selectValue}
                          onChange={(e) => {
                            const val = e.target.value;
                            if (val === "none") {
                              setGpuFpsCustomUid(null);
                              setGpuFpsCustomText("");
                              updateAction({ ...action, target_fps: null });
                            } else if (val === "custom") {
                              const seed = targetFps ?? { num: 48, den: 1 };
                              setGpuFpsCustomUid(selectedRow.uid);
                              setGpuFpsCustomText(
                                seed.den === 1 ? `${seed.num}` : `${seed.num}/${seed.den}`
                              );
                              updateAction({ ...action, target_fps: seed });
                            } else {
                              const found = FPS_PRESETS.find((p) => p.value === val);
                              setGpuFpsCustomUid(null);
                              setGpuFpsCustomText("");
                              updateAction({
                                ...action,
                                target_fps: found?.rational ?? null,
                              });
                            }
                          }}
                        >
                          {FPS_PRESETS.map((p) => (
                            <option key={p.value} value={p.value}>
                              {p.value === "none" ? t("prop.gpuTargetFpsKeepSource") : p.label}
                            </option>
                          ))}
                          <option value="custom">{t("prop.gpuCustomFps")}</option>
                        </select>
                      </div>

                      {isCustomActive && (
                        <div className="prop-row">
                          <label className="prop-label">{t("prop.gpuCustomFps")}</label>
                          <div style={{ display: "flex", flexDirection: "column", gap: 3, flex: 1 }}>
                            <input
                              type="text"
                              placeholder={t("prop.gpuCustomFpsPlaceholder")}
                              value={effectiveCustomInput}
                              onChange={(e) => {
                                const raw = e.target.value;
                                setGpuFpsCustomUid(selectedRow.uid);
                                setGpuFpsCustomText(raw);
                                const parsed = parseCustomFpsInput(raw);
                                if (parsed) {
                                  updateAction({ ...action, target_fps: parsed });
                                }
                              }}
                            />
                            <span
                              style={{
                                fontSize: 11,
                                color: parsedCustom ? "var(--text-secondary)" : "var(--danger, #e05252)",
                              }}
                            >
                              {parsedCustom
                                ? `= ${(parsedCustom.num / parsedCustom.den).toFixed(3)} fps (${parsedCustom.num}/${parsedCustom.den})`
                                : t("prop.gpuCustomFpsInvalid")}
                            </span>
                          </div>
                        </div>
                      )}

                      {targetFps && (
                        <>
                          <div className="prop-row">
                            <label className="prop-label">{t("prop.gpuFpsMode")}</label>
                            <select
                              value={fpsMode}
                              onChange={(e) =>
                                updateAction({
                                  ...action,
                                  fps_mode: e.target.value as VideoFpsChangeMode,
                                })
                              }
                            >
                              <option value="keep_duration">
                                {t("prop.gpuFpsMode.keepDuration")}
                              </option>
                              <option value="change_duration">
                                {t("prop.gpuFpsMode.changeDuration")}
                              </option>
                            </select>
                          </div>

                          {fpsMode === "change_duration" && (
                            <>
                              <label className="prop-inline">
                                <input
                                  type="checkbox"
                                  checked={action.preserve_audio_pitch ?? true}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      preserve_audio_pitch: e.target.checked,
                                    })
                                  }
                                />
                                <span>{t("prop.sox.preservePitch")}</span>
                              </label>

                              {sourceFps ? (
                                (() => {
                                  const srcVal = sourceFps.num / sourceFps.den;
                                  const dstVal = targetFps.num / targetFps.den;
                                  const factor = dstVal / srcVal;
                                  const newDurMs =
                                    sourceDurationMs != null && factor > 0
                                      ? Math.round(sourceDurationMs / factor)
                                      : null;
                                  return (
                                    <div
                                      className="alert-box"
                                      style={{
                                        display: "flex",
                                        flexDirection: "column",
                                        gap: 4,
                                        fontSize: 11.5,
                                      }}
                                    >
                                      <strong className="mono">
                                        {srcVal.toFixed(3)} → {dstVal.toFixed(3)} fps ({factor.toFixed(3)}×)
                                        {sourceDurationMs != null && newDurMs != null
                                          ? ` • ${formatDurationMs(sourceDurationMs)} → ${formatDurationMs(newDurMs)}`
                                          : ""}
                                      </strong>
                                      <span>{t("prop.gpuFpsRecalibrateNote")}</span>
                                    </div>
                                  );
                                })()
                              ) : (
                                <div className="alert-box warn" style={{ fontSize: 11.5 }}>
                                  {t("prop.gpuFpsSourceUnknownWarn")}
                                </div>
                              )}
                            </>
                          )}
                        </>
                      )}
                    </>
                  );
                })()}
              </div>
            )}
          </div>
        )}

        {/* Section 5: Audio Transcoding & Speed Conversion */}
        {action.op === "transcode_audio" && (
          <div className="prop-section">
            <button className="prop-section-toggle" onClick={() => toggle("audio_enc")}>
              {openSections.audio_enc ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              <span>{t("prop.section.audioEnc")}</span>
            </button>
            {openSections.audio_enc && (
              <div className="prop-section-body">
                <div className="prop-row">
                  <label className="prop-label">{t("prop.targetCodec")}</label>
                  <select
                    value={action.target_codec}
                    onChange={(e) =>
                      updateAction({
                        ...action,
                        target_codec: e.target.value as TargetAudioCodec,
                      })
                    }
                  >
                    <option value="eac3">{t("prop.audio.eac3")}</option>
                    <option value="ac3">{t("prop.audio.ac3")}</option>
                    <option value="aac">AAC</option>
                    <option value="flac">{t("prop.audio.flac")}</option>
                    <option value="alac">{t("prop.audio.alac")}</option>
                    <option value="opus">Opus</option>
                    <option value="wav_s24le">{t("prop.audio.wav24")}</option>
                    <option value="wav_s16le">{t("prop.audio.wav16")}</option>
                    <option value="pcm_s24le">{t("prop.audio.pcm24")}</option>
                    <option value="pcm_s16le">{t("prop.audio.pcm16")}</option>
                  </select>
                </div>

                <div className="prop-row">
                  <label className="prop-label">{t("prop.bitrateKbps")}</label>
                  <input
                    type="number"
                    min={64}
                    placeholder={t("prop.bitrateAutoPlaceholder")}
                    value={action.bitrate_kbps ?? ""}
                    onChange={(e) =>
                      updateAction({
                        ...action,
                        bitrate_kbps:
                          e.target.value === "" ? null : Number.parseInt(e.target.value, 10) || null,
                      })
                    }
                  />
                </div>

                <div className="prop-row">
                  <label className="prop-label">{t("prop.channels")}</label>
                  <select
                    value={action.channels ?? ""}
                    onChange={(e) =>
                      updateAction({
                        ...action,
                        channels:
                          e.target.value === "" ? null : Number.parseInt(e.target.value, 10),
                      })
                    }
                  >
                    <option value="">{t("prop.keepOriginalChannels")}</option>
                    <option value="2">{t("prop.channels2")}</option>
                    <option value="6">{t("prop.channels6")}</option>
                    <option value="8">{t("prop.channels8")}</option>
                  </select>
                </div>

                <div className="prop-row">
                  <label className="prop-label">{t("prop.sampleRate")}</label>
                  <select
                    value={action.sample_rate_hz ?? ""}
                    onChange={(e) =>
                      updateAction({
                        ...action,
                        sample_rate_hz:
                          e.target.value === "" ? null : Number.parseInt(e.target.value, 10),
                      })
                    }
                  >
                    <option value="">{t("prop.originalSampleRate")}</option>
                    <option value="48000">48000 Hz</option>
                    <option value="44100">44100 Hz</option>
                    <option value="96000">96000 Hz</option>
                  </select>
                </div>

                <label className="prop-inline">
                  <input
                    type="checkbox"
                    checked={action.speed_conversion != null}
                    onChange={(e) =>
                      updateAction({
                        ...action,
                        speed_conversion: e.target.checked
                          ? { mode: { preset: "pal25_to_film23976" }, preserve_pitch: true }
                          : null,
                      })
                    }
                  />
                  <span>{t("prop.soxSpeedToggle")}</span>
                </label>

                {action.speed_conversion && (
                  <>
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.soxPreset")}</label>
                      <select
                        value={action.speed_conversion.mode.preset}
                        onChange={(e) => {
                          const p = e.target.value;
                          updateAction({
                            ...action,
                            speed_conversion: {
                              preserve_pitch: action.speed_conversion?.preserve_pitch ?? true,
                              mode:
                                p === "custom_factor"
                                  ? { preset: "custom_factor", factor: 0.95904 }
                                  : ({ preset: p } as typeof action.speed_conversion.mode),
                            },
                          });
                        }}
                      >
                        <option value="pal25_to_film23976">25.000 fps → 23.976 fps</option>
                        <option value="film23976_to_pal25">23.976 fps → 25.000 fps</option>
                        <option value="pal25_to_film24">25.000 fps → 24.000 fps</option>
                        <option value="film24_to_film23976">24.000 fps → 23.976 fps</option>
                        <option value="custom_factor">{t("prop.sox.customFactor")}</option>
                      </select>
                    </div>

                    {action.speed_conversion.mode.preset === "custom_factor" && (
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.sox.speedFactor")}</label>
                        <input
                          type="number"
                          step="0.00001"
                          value={action.speed_conversion.mode.factor}
                          onChange={(e) =>
                            updateAction({
                              ...action,
                              speed_conversion: {
                                preserve_pitch: action.speed_conversion?.preserve_pitch ?? true,
                                mode: {
                                  preset: "custom_factor",
                                  factor: Number.parseFloat(e.target.value) || 1.0,
                                },
                              },
                            })
                          }
                        />
                      </div>
                    )}

                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={action.speed_conversion.preserve_pitch}
                        onChange={(e) =>
                          updateAction({
                            ...action,
                            speed_conversion: action.speed_conversion
                              ? { ...action.speed_conversion, preserve_pitch: e.target.checked }
                              : null,
                          })
                        }
                      />
                      <span>{t("prop.sox.preservePitch")}</span>
                    </label>
                  </>
                )}
              </div>
            )}
          </div>
        )}

        {/* Section 6: Convert subtitle format */}
        {action.op === "ocr_subtitle" && (
          <div className="prop-section">
            <button className="prop-section-toggle" onClick={() => toggle("sub_ocr")}>
              {openSections.sub_ocr ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              <span>{t("prop.section.subOcr")}</span>
            </button>
            {openSections.sub_ocr && (() => {
              const normalizedOcrLang = normalizeOcrLanguageCode(action.language);
              const isSourceGraphical =
                track.details.type === "subtitle" && track.details.is_graphical;
              const isTargetGraphical =
                action.target_format === "sup" || action.target_format === "vob_sub";
              const usesOcr = isSourceGraphical && !isTargetGraphical;
              const ocrEngine: OcrEngineKind = action.engine ?? "paddle_ocr";
              const tessParams = action.tesseract ?? defaultTesseractOcrParams();
              const paddleParams = action.paddle ?? defaultPaddleOcrParams();
              const vlmParams = action.vision_llm ?? defaultVisionLlmOcrParams();
              const vlmInstalled = Boolean(visionLlmStatus?.installed);
              const engineLabel =
                ocrEngine === "tesseract"
                  ? "Tesseract 5"
                  : ocrEngine === "vision_llm"
                    ? "Vision-LLM"
                    : "PaddleOCR";
              const selectEngine = (next: OcrEngineKind) =>
                updateAction({
                  ...action,
                  engine: next,
                  tesseract: tessParams,
                  paddle: paddleParams,
                  vision_llm: vlmParams,
                });
              const resetCurrentEngineParams = () => {
                if (ocrEngine === "tesseract") {
                  updateAction({
                    ...action,
                    engine: ocrEngine,
                    tesseract: defaultTesseractOcrParams(),
                  });
                } else if (ocrEngine === "paddle_ocr") {
                  updateAction({
                    ...action,
                    engine: ocrEngine,
                    paddle: defaultPaddleOcrParams(),
                  });
                } else {
                  updateAction({
                    ...action,
                    engine: ocrEngine,
                    vision_llm: defaultVisionLlmOcrParams(),
                  });
                }
              };
              const vlmProgressPct = Math.round(visionLlmProgress?.percent ?? 0);
              const vlmStageText = visionLlmProgress
                ? visionLlmProgress.stage === "downloading"
                  ? t("ocrAddon.stage.downloading", { file: visionLlmProgress.current_file })
                  : visionLlmProgress.stage === "verifying"
                    ? t("ocrAddon.stage.verifying", { file: visionLlmProgress.current_file })
                    : visionLlmProgress.stage === "extracting"
                      ? t("ocrAddon.stage.extracting", { file: visionLlmProgress.current_file })
                      : visionLlmProgress.stage === "completed"
                        ? t("ocrAddon.stage.completed")
                        : t("ocrAddon.stage.cancelled")
                : "";
              return (
                <div className="prop-section-body">
                  <div className="prop-row">
                    <label className="prop-label">{t("prop.outputFormat")}</label>
                    <select
                      value={action.target_format}
                      onChange={(e) =>
                        updateAction({
                          ...action,
                          target_format: e.target.value as TargetSubtitleFormat,
                        })
                      }
                    >
                      <option value="srt">SubRip (.srt)</option>
                      <option value="ass">Advanced SubStation Alpha (.ass)</option>
                      <option value="vob_sub">VobSub (.sub / .idx)</option>
                      <option value="sup">Blu-ray PGS (.sup)</option>
                      <option value="web_vtt">WebVTT (.vtt)</option>
                    </select>
                  </div>
                  {!usesOcr && (
                    <div
                      className="alert-box"
                      style={{ fontSize: 11.5, padding: "6px 8px" }}
                    >
                      {isSourceGraphical && isTargetGraphical
                        ? t("prop.sub.imgToImgNotice")
                        : !isSourceGraphical && isTargetGraphical
                          ? t("prop.sub.textToImgNotice")
                          : t("prop.sub.textToTextNotice")}
                    </div>
                  )}
                  {usesOcr && (
                    <>
                      <div className="prop-row-stack">
                        <label className="prop-label">{t("prop.ocr.engineLabel")}</label>
                        <div
                          className="ocr-engine-stack"
                          role="radiogroup"
                          aria-label={t("prop.ocr.engineLabel")}
                        >
                          <button
                            type="button"
                            role="radio"
                            aria-checked={ocrEngine === "tesseract"}
                            className={`ocr-engine-btn ${ocrEngine === "tesseract" ? "selected" : ""}`}
                            onClick={() => selectEngine("tesseract")}
                          >
                            <span className="ocr-engine-title-row">Tesseract 5</span>
                            <span className="ocr-engine-right">
                              <span className="ocr-tier-badge faster">
                                {t("prop.ocr.tier.faster")}
                              </span>
                            </span>
                          </button>

                          <button
                            type="button"
                            role="radio"
                            aria-checked={ocrEngine === "paddle_ocr"}
                            className={`ocr-engine-btn ${ocrEngine === "paddle_ocr" ? "selected" : ""}`}
                            onClick={() => selectEngine("paddle_ocr")}
                          >
                            <span className="ocr-engine-title-row">PaddleOCR</span>
                            <span className="ocr-engine-right">
                              <span className="ocr-tier-badge balanced">
                                {t("prop.ocr.tier.balanced")}
                              </span>
                            </span>
                          </button>

                          <button
                            type="button"
                            role="radio"
                            aria-checked={ocrEngine === "vision_llm"}
                            className={`ocr-engine-btn ${ocrEngine === "vision_llm" ? "selected" : ""} ${!vlmInstalled ? "dimmed" : ""}`}
                            onClick={() => selectEngine("vision_llm")}
                          >
                            <span className="ocr-engine-title-row">Vision-LLM</span>
                            <span className="ocr-engine-right">
                              <span className="ocr-tier-badge best">
                                {t("prop.ocr.tier.best")}
                              </span>
                              {!vlmInstalled && <Download size={13} />}
                            </span>
                          </button>
                        </div>
                      </div>

                      <div className="prop-row">
                        <label className="prop-label">{t("prop.ocrLanguage")}</label>
                        <select
                          value={normalizedOcrLang}
                          onChange={(e) =>
                            updateAction({
                              ...action,
                              language: e.target.value ? e.target.value : null,
                            })
                          }
                        >
                          <option value="">{t("prop.ocrAutoTrackLang")}</option>
                          {normalizedOcrLang && !isKnownOcrLanguageCode(normalizedOcrLang) && (
                            <option value={normalizedOcrLang}>
                              {t("prop.ocrCustomLang", { code: normalizedOcrLang })}
                            </option>
                          )}
                          <optgroup label={t("prop.ocrPrimaryGroup")}>
                            {ocrLanguages.primary.map((lang) => (
                              <option key={lang.code} value={lang.code}>
                                {lang.label} ({lang.code})
                              </option>
                            ))}
                          </optgroup>
                          <optgroup label={t("prop.ocrOtherGroup")}>
                            {ocrLanguages.other.map((lang) => (
                              <option key={lang.code} value={lang.code}>
                                {lang.label} ({lang.code})
                              </option>
                            ))}
                          </optgroup>
                        </select>
                      </div>
                    </>
                  )}
                  {!isTargetGraphical && (
                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={action.fix_common_errors}
                        onChange={(e) =>
                          updateAction({ ...action, fix_common_errors: e.target.checked })
                        }
                      />
                      <span>
                        {usesOcr ? t("prop.ocrFixErrors") : t("prop.sub.fixErrorsText")}
                      </span>
                    </label>
                  )}
                  {usesOcr && action.target_format === "ass" && (
                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={Boolean(action.auto_detect_assa_alignment)}
                        onChange={(e) =>
                          updateAction({
                            ...action,
                            auto_detect_assa_alignment: e.target.checked,
                          })
                        }
                      />
                      <span>{t("prop.ocr.assaAlign")}</span>
                    </label>
                  )}
                  {usesOcr && ocrEngine === "vision_llm" && !vlmInstalled && (
                    <div className="ocr-addon-notice">
                      <div className="ocr-addon-notice-title">
                        <Info size={14} />
                        <span>{t("prop.ocr.vlm.notInstalledTitle")}</span>
                      </div>
                      <div className="ocr-addon-notice-desc">
                        {t("prop.ocr.vlm.notInstalledDesc")}
                      </div>
                      {visionLlmInstalling ? (
                        <div className="ocr-progress-wrap">
                          <div className="ocr-progress-meta">
                            <span>{vlmStageText}</span>
                            <span className="mono">{vlmProgressPct}%</span>
                          </div>
                          <div className="ocr-progress-track">
                            <div
                              className="ocr-progress-fill"
                              style={{ width: `${vlmProgressPct}%` }}
                            />
                          </div>
                          <button
                            type="button"
                            className="btn btn-sm ocr-addon-install-full"
                            onClick={() => void onCancelVisionLlmInstall()}
                          >
                            <X size={13} />
                            <span>{t("ocrAddon.cancelBtn")}</span>
                          </button>
                        </div>
                      ) : (
                        <button
                          type="button"
                          className="btn btn-primary ocr-addon-install-full"
                          disabled={isBusy}
                          onClick={() => void onInstallVisionLlm()}
                        >
                          <Download size={14} />
                          <span>{t("prop.ocr.vlm.installBtn")}</span>
                        </button>
                      )}
                    </div>
                  )}
                  {usesOcr && !(ocrEngine === "vision_llm" && !vlmInstalled) && (
                    <div className="ocr-params-box">
                      <div className="ocr-params-header">
                        <button
                          type="button"
                          className="ocr-params-toggle"
                          onClick={() => toggle("ocr_model_params")}
                        >
                          {openSections.ocr_model_params ? (
                            <ChevronDown size={13} />
                          ) : (
                            <ChevronRight size={13} />
                          )}
                          <span>{t("prop.ocr.paramsTitle", { engine: engineLabel })}</span>
                        </button>
                        <button
                          type="button"
                          className="ocr-params-reset"
                          onClick={resetCurrentEngineParams}
                        >
                          {t("prop.ocr.resetParams")}
                        </button>
                      </div>
                      {openSections.ocr_model_params && (
                        <div className="ocr-params-body">
                          {ocrEngine === "tesseract" && (
                            <>
                              <div className="prop-row">
                                <label className="prop-label">{t("prop.ocr.tess.psm")}</label>
                                <select
                                  value={tessParams.psm == null ? "auto" : String(tessParams.psm)}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      engine: "tesseract",
                                      tesseract: {
                                        ...tessParams,
                                        psm:
                                          e.target.value === "auto"
                                            ? null
                                            : Number.parseInt(e.target.value, 10),
                                      },
                                    })
                                  }
                                >
                                  <option value="auto">{t("prop.ocr.tess.psmAuto")}</option>
                                  <option value="6">{t("prop.ocr.tess.psm6")}</option>
                                  <option value="7">{t("prop.ocr.tess.psm7")}</option>
                                  <option value="11">{t("prop.ocr.tess.psm11")}</option>
                                </select>
                              </div>
                              <label className="prop-inline">
                                <input
                                  type="checkbox"
                                  checked={tessParams.isolate_colors}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      engine: "tesseract",
                                      tesseract: {
                                        ...tessParams,
                                        isolate_colors: e.target.checked,
                                      },
                                    })
                                  }
                                />
                                <span>{t("prop.ocr.isolateColors")}</span>
                              </label>
                            </>
                          )}

                          {ocrEngine === "paddle_ocr" && (
                            <>
                              <div className="prop-row">
                                <label className="prop-label">{t("prop.ocr.paddle.provider")}</label>
                                <select
                                  value={paddleParams.execution_provider}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      engine: "paddle_ocr",
                                      paddle: {
                                        ...paddleParams,
                                        execution_provider: e.target
                                          .value as PaddleExecutionProvider,
                                      },
                                    })
                                  }
                                >
                                  <option value="auto">{t("prop.ocr.paddle.auto")}</option>
                                  <option value="direct_ml">
                                    {t("prop.ocr.paddle.directml")}
                                  </option>
                                  <option value="cpu">{t("prop.ocr.paddle.cpu")}</option>
                                </select>
                              </div>
                              <div className="prop-row">
                                <label className="prop-label">
                                  {t("prop.ocr.paddle.detThresh")}
                                </label>
                                <div className="ocr-slider-row">
                                  <input
                                    type="range"
                                    min={0.1}
                                    max={0.6}
                                    step={0.05}
                                    value={paddleParams.det_db_thresh}
                                    onChange={(e) =>
                                      updateAction({
                                        ...action,
                                        engine: "paddle_ocr",
                                        paddle: {
                                          ...paddleParams,
                                          det_db_thresh: Number.parseFloat(e.target.value),
                                        },
                                      })
                                    }
                                  />
                                  <span className="mono ocr-slider-val">
                                    {paddleParams.det_db_thresh.toFixed(2)}
                                  </span>
                                </div>
                              </div>
                              <div className="prop-row">
                                <label className="prop-label">{t("prop.ocr.paddle.minConf")}</label>
                                <div className="ocr-slider-row">
                                  <input
                                    type="range"
                                    min={0.5}
                                    max={0.95}
                                    step={0.05}
                                    value={paddleParams.min_confidence}
                                    onChange={(e) =>
                                      updateAction({
                                        ...action,
                                        engine: "paddle_ocr",
                                        paddle: {
                                          ...paddleParams,
                                          min_confidence: Number.parseFloat(e.target.value),
                                        },
                                      })
                                    }
                                  />
                                  <span className="mono ocr-slider-val">
                                    {paddleParams.min_confidence.toFixed(2)}
                                  </span>
                                </div>
                              </div>
                              <label className="prop-inline">
                                <input
                                  type="checkbox"
                                  checked={paddleParams.isolate_colors}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      engine: "paddle_ocr",
                                      paddle: {
                                        ...paddleParams,
                                        isolate_colors: e.target.checked,
                                      },
                                    })
                                  }
                                />
                                <span>{t("prop.ocr.isolateColors")}</span>
                              </label>
                            </>
                          )}

                          {ocrEngine === "vision_llm" && vlmInstalled && (
                            <>
                              <div className="prop-row">
                                <label className="prop-label">{t("prop.ocr.vlm.accel")}</label>
                                <select
                                  value={vlmParams.acceleration}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      engine: "vision_llm",
                                      vision_llm: {
                                        ...vlmParams,
                                        acceleration: e.target.value as VisionLlmAcceleration,
                                      },
                                    })
                                  }
                                >
                                  <option value="auto">{t("prop.ocr.vlm.auto")}</option>
                                  <option value="vulkan">{t("prop.ocr.vlm.vulkan")}</option>
                                  <option value="cpu">{t("prop.ocr.vlm.cpu")}</option>
                                </select>
                              </div>
                              <div className="prop-row">
                                <label className="prop-label">{t("prop.ocr.vlm.temp")}</label>
                                <div className="ocr-slider-row">
                                  <input
                                    type="range"
                                    min={0.0}
                                    max={0.5}
                                    step={0.05}
                                    value={vlmParams.temperature}
                                    onChange={(e) =>
                                      updateAction({
                                        ...action,
                                        engine: "vision_llm",
                                        vision_llm: {
                                          ...vlmParams,
                                          temperature: Number.parseFloat(e.target.value),
                                        },
                                      })
                                    }
                                  />
                                  <span className="mono ocr-slider-val">
                                    {vlmParams.temperature.toFixed(2)}
                                  </span>
                                </div>
                              </div>
                              <div className="prop-row">
                                <label className="prop-label">{t("prop.ocr.vlm.prompt")}</label>
                                <input
                                  type="text"
                                  value={vlmParams.custom_prompt ?? ""}
                                  placeholder={t("prop.ocr.vlm.promptPlaceholder")}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      engine: "vision_llm",
                                      vision_llm: {
                                        ...vlmParams,
                                        custom_prompt: e.target.value ? e.target.value : null,
                                      },
                                    })
                                  }
                                />
                              </div>
                              <label className="prop-inline">
                                <input
                                  type="checkbox"
                                  checked={vlmParams.isolate_colors}
                                  onChange={(e) =>
                                    updateAction({
                                      ...action,
                                      engine: "vision_llm",
                                      vision_llm: {
                                        ...vlmParams,
                                        isolate_colors: e.target.checked,
                                      },
                                    })
                                  }
                                />
                                <span>{t("prop.ocr.isolateColors")}</span>
                              </label>
                            </>
                          )}
                        </div>
                      )}
                    </div>
                  )}
                  {visionLlmInstalling && ocrEngine !== "vision_llm" && (
                    <div className="prop-inline" style={{ fontSize: 11, color: "var(--text-secondary)" }}>
                      <Loader2 size={12} className="icon-spin" />
                      <span>{vlmStageText} ({vlmProgressPct}%)</span>
                    </div>
                  )}
                </div>
              );
            })()}
          </div>
        )}

        {/* Section: Chapters list preview */}
        {track.kind === "chapters" && (() => {
          const sourceChapters = sources[selectedRow.sourceInputIndex]?.graph.chapters ?? [];
          return (
            <div className="prop-section">
              <button className="prop-section-toggle" onClick={() => toggle("chapters_list")}>
                {openSections.chapters_list ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                <span>{t("prop.chapters.section", { count: sourceChapters.length })}</span>
              </button>
              {openSections.chapters_list && (
                <div className="prop-section-body" style={{ padding: 0 }}>
                  {sourceChapters.length === 0 ? (
                    <div style={{ padding: 8, color: "var(--text-muted)", fontSize: 11.5 }}>
                      {t("prop.chapters.empty")}
                    </div>
                  ) : (
                    <div className="chapters-preview-wrap">
                      <table className="data-table tracks-table chapters-preview-table">
                        <thead>
                          <tr>
                            <th style={{ width: 36 }}>{t("prop.chapters.colIndex")}</th>
                            <th style={{ width: 92 }}>{t("prop.chapters.colStart")}</th>
                            <th>{t("prop.chapters.colTitle")}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {sourceChapters.map((ch, idx) => (
                            <tr key={idx}>
                              <td className="mono">{idx + 1}</td>
                              <td className="mono">{formatChapterTimestamp(ch.start_ms)}</td>
                              <td>{ch.title}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>
              )}
            </div>
          );
        })()}

        {/* Section 7: Source information */}
        <div className="prop-section">
          <button className="prop-section-toggle" onClick={() => toggle("source_info")}>
            {openSections.source_info ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
            <span>{t("prop.section.sourceInfo")}</span>
          </button>
          {openSections.source_info && (
            <div className="prop-section-body">
              <div className="kv-info-grid">
                <span className="prop-label">{t("prop.codecIdName")}</span>
                <span className="mono">
                  {track.codec_id} ({track.codec_name})
                </span>
                <span className="prop-label">{t("prop.containerId")}</span>
                <span className="mono">{track.container_track_id ?? "-"}</span>
                <span className="prop-label">{t("prop.bitrate")}</span>
                <span className="mono">{formatBitrate(track.bitrate_bps)}</span>
                <span className="prop-label">{t("prop.originalDelay")}</span>
                <span className="mono">{track.delay_ms} ms</span>

                {track.details.type === "video" && (
                  <>
                    <span className="prop-label">{t("prop.resolution")}</span>
                    <span className="mono">
                      {track.details.width}×{track.details.height}
                    </span>
                    <span className="prop-label">{t("prop.frameRate")}</span>
                    <span className="mono">{formatRational(track.details.frame_rate)}</span>
                    <span className="prop-label">{t("prop.bitDepth")}</span>
                    <span className="mono">
                      {track.details.bit_depth ? `${track.details.bit_depth}-bit` : "-"}
                    </span>
                    <span className="prop-label">{t("prop.colorimetry")}</span>
                    <span className="mono">
                      {[
                        track.details.color_primaries,
                        track.details.transfer_characteristics,
                        track.details.matrix_coefficients,
                      ]
                        .filter(Boolean)
                        .join(" / ") || "-"}
                    </span>
                    <span className="prop-label">Dolby Vision:</span>
                    <span className="mono">
                      {track.details.hdr.dolby_vision
                        ? `${formatDvProfile(track.details.hdr.dolby_vision.profile)} (${
                            track.details.hdr.dolby_vision.codec_string ?? "-"
                          })${
                            track.details.hdr.dolby_vision.enhancement_layer
                              ? ` [${track.details.hdr.dolby_vision.enhancement_layer.toUpperCase()}]`
                              : ""
                          }`
                        : t("common.no")}
                    </span>
                    <span className="prop-label">HDR10 / HDR10+:</span>
                    <span className="mono">
                      {track.details.hdr.has_hdr10_plus
                        ? "HDR10+"
                        : track.details.hdr.is_hdr10
                          ? "HDR10"
                          : track.details.hdr.is_hlg
                            ? "HLG"
                            : "SDR"}
                      {track.details.hdr.max_cll != null
                        ? ` (MaxCLL ${track.details.hdr.max_cll}, MaxFALL ${track.details.hdr.max_fall ?? 0})`
                        : ""}
                    </span>
                  </>
                )}

                {track.details.type === "audio" && (
                  <>
                    <span className="prop-label">{t("prop.channelsLayout")}</span>
                    <span className="mono">
                      {track.details.channels} ({track.details.channel_layout ?? "-"})
                    </span>
                    <span className="prop-label">{t("prop.sampleRate")}</span>
                    <span className="mono">
                      {track.details.sample_rate_hz ? `${track.details.sample_rate_hz} Hz` : "-"}
                    </span>
                    <span className="prop-label">{t("prop.extensions")}</span>
                    <span className="mono">
                      {[
                        track.details.is_lossless ? "Lossless" : "Lossy",
                        track.details.has_atmos ? "Atmos" : null,
                        track.details.has_dts_x ? "DTS:X" : null,
                        track.details.dialnorm_db != null
                          ? `Dialnorm ${track.details.dialnorm_db} dB`
                          : null,
                      ]
                        .filter(Boolean)
                        .join(" • ")}
                    </span>
                  </>
                )}

                {track.details.type === "subtitle" && (
                  <>
                    <span className="prop-label">{t("prop.format")}</span>
                    <span className="mono">{track.details.format.toUpperCase()}</span>
                    <span className="prop-label">{t("prop.type")}</span>
                    <span>
                      {track.details.is_graphical ? t("prop.graphicalSub") : t("prop.textSub")}
                    </span>
                  </>
                )}

                {track.details.type === "chapters" && (
                  <>
                    <span className="prop-label">{t("prop.format")}</span>
                    <span className="mono">{track.details.format}</span>
                    <span className="prop-label">{t("prop.type")}</span>
                    <span>{t("chapters.countBadge", { count: track.details.count })}</span>
                  </>
                )}

                {track.details.type === "attachment" && (
                  <>
                    <span className="prop-label">{t("mux.col.fileName")}</span>
                    <span className="mono">{track.details.file_name}</span>
                    <span className="prop-label">{t("prop.type")}</span>
                    <span>
                      {track.details.is_cover_art
                        ? t("trackKind.coverArt")
                        : t("trackKind.attachment")}
                    </span>
                    <span className="prop-label">MIME:</span>
                    <span className="mono">{track.details.mime_type ?? "-"}</span>
                    {track.details.size_bytes != null && (
                      <>
                        <span className="prop-label">{t("info.size")}</span>
                        <span className="mono">{formatBytes(track.details.size_bytes)}</span>
                      </>
                    )}
                    {track.details.width != null && track.details.height != null && (
                      <>
                        <span className="prop-label">{t("prop.resolution")}</span>
                        <span className="mono">
                          {track.details.width}×{track.details.height}
                        </span>
                      </>
                    )}
                    {track.details.description && (
                      <>
                        <span className="prop-label">{t("presetEditor.description")}</span>
                        <span>{track.details.description}</span>
                      </>
                    )}
                  </>
                )}
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
});
