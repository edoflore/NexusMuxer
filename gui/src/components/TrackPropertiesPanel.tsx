import React, { useMemo, useState } from "react";
import { ChevronDown, ChevronRight, Scan, ShieldAlert } from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type {
  AutoCropResult,
  DvFelAnalysis,
  FelBakeEncoderBackend,
  HardwareCapabilities,
  NormalizedTrackAction,
  NormalizedTrackOperation,
  Rational,
  SourceEntry,
  TargetAudioCodec,
  TargetSubtitleFormat,
  TargetVideoCodec,
  TrackRowState,
  VideoEncoderBackend,
} from "../types/ipc";
import {
  formatBitrate,
  formatDvProfile,
  formatRational,
  getDefaultFelBakePreset,
  getDefaultPresetForBackend,
  getFelBakePresets,
  getPreferredEncoderForWorkload,
  getPreferredFelBakeBackend,
  getPresetsForBackend,
  getVendorForBackend,
  gpuSupportsCodecEncode,
} from "../utils/format";
import {
  getLocalizedOcrLanguages,
  isKnownOcrLanguageCode,
  normalizeOcrLanguageCode,
} from "../utils/ocrLanguages";

interface TrackPropertiesPanelProps {
  selectedRow: TrackRowState | null;
  sources: SourceEntry[];
  hardware: HardwareCapabilities | null;
  isBusy: boolean;
  onUpdateRow: (
    uid: string,
    updater: (row: TrackRowState) => TrackRowState
  ) => void;
  onDetectCrop: (sourceIndex: number) => Promise<AutoCropResult | null>;
}

const FPS_PRESETS: Array<{ value: string; label?: string; rational: Rational | null }> = [
  { value: "none", rational: null },
  { label: "23.976 fps (24000/1001)", value: "24000/1001", rational: { num: 24000, den: 1001 } },
  { label: "24.000 fps (24/1)", value: "24/1", rational: { num: 24, den: 1 } },
  { label: "25.000 fps PAL (25/1)", value: "25/1", rational: { num: 25, den: 1 } },
  { label: "29.970 fps (30000/1001)", value: "30000/1001", rational: { num: 30000, den: 1001 } },
  { label: "50.000 fps (50/1)", value: "50/1", rational: { num: 50, den: 1 } },
  { label: "59.940 fps (60000/1001)", value: "60000/1001", rational: { num: 60000, den: 1001 } },
  { label: "60.000 fps (60/1)", value: "60/1", rational: { num: 60, den: 1 } },
];

type ActionSelectValue =
  | "copy"
  | "drop"
  | "hdr:convert_dv7_to81"
  | "hdr:bake_dv7_fel_to81"
  | "hdr:strip_dolby_vision_to_hdr10"
  | "hdr:strip_hdr10_plus"
  | "hdr:convert_hdr10_plus_to_dv81"
  | "hdr:inject_rpu"
  | "hdr:inject_hdr10_plus"
  | "hdr:extract_rpu_only"
  | "hdr:demux_dv_layers"
  | "transcode_video"
  | "transcode_audio"
  | "extract_audio_core"
  | "ocr_subtitle";

function actionToSelectValue(action: NormalizedTrackAction): ActionSelectValue {
  if (action.op === "process_hdr") {
    return `hdr:${action.mode}` as ActionSelectValue;
  }
  return action.op;
}

function buildDefaultAction(
  val: ActionSelectValue,
  trackLanguage?: string | null,
  hardware?: HardwareCapabilities | null,
  hasDynamicHdr?: boolean
): NormalizedTrackAction {
  switch (val) {
    case "copy":
      return { op: "copy" };
    case "drop":
      return { op: "drop" };
    case "hdr:convert_dv7_to81":
      return { op: "process_hdr", mode: "convert_dv7_to81", crop_rpu: true, explicit_crop: null };
    case "hdr:bake_dv7_fel_to81": {
      const { backend, gpuDeviceId } = getPreferredFelBakeBackend(hardware);
      return {
        op: "process_hdr",
        mode: "bake_dv7_fel_to81",
        backend,
        gpu_device_id: gpuDeviceId,
        quality: 18,
        preset: getDefaultFelBakePreset(backend),
        crop: { mode: "auto_hw" },
        use_vs_resizer: true,
      };
    }
    case "hdr:strip_dolby_vision_to_hdr10":
      return { op: "process_hdr", mode: "strip_dolby_vision_to_hdr10" };
    case "hdr:strip_hdr10_plus":
      return { op: "process_hdr", mode: "strip_hdr10_plus" };
    case "hdr:convert_hdr10_plus_to_dv81":
      return { op: "process_hdr", mode: "convert_hdr10_plus_to_dv81" };
    case "hdr:inject_rpu":
      return {
        op: "process_hdr",
        mode: "inject_rpu",
        rpu_input_index: 1,
        crop_rpu: true,
        explicit_crop: null,
      };
    case "hdr:inject_hdr10_plus":
      return { op: "process_hdr", mode: "inject_hdr10_plus", json_input_index: 1 };
    case "hdr:extract_rpu_only":
      return { op: "process_hdr", mode: "extract_rpu_only", convert_to_81: true, crop_rpu: true };
    case "hdr:demux_dv_layers":
      return { op: "process_hdr", mode: "demux_dv_layers", include_el: true };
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
        language: normalizeOcrLanguageCode(trackLanguage) || null,
        fix_common_errors: true,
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
  selectedRow,
  sources,
  hardware,
  isBusy,
  onUpdateRow,
  onDetectCrop,
}) => {
  const { t, localeMeta, formatTrackKind } = useI18n();
  const [openSections, setOpenSections] = useState<Record<string, boolean>>({
    general: true,
    timing: true,
    hdr: true,
    video_enc: true,
    audio_enc: true,
    sub_ocr: true,
    chapters_list: true,
    source_info: true,
  });
  const [felCheckBusy, setFelCheckBusy] = useState(false);
  const [felCheckResult, setFelCheckResult] = useState<DvFelAnalysis | null>(null);
  const [felCheckError, setFelCheckError] = useState<string | null>(null);

  const ocrLanguages = useMemo(
    () => getLocalizedOcrLanguages(localeMeta.bcp47),
    [localeMeta.bcp47]
  );

  const toggle = (key: string) =>
    setOpenSections((prev) => ({ ...prev, [key]: !prev[key] }));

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

  const triBoolValue = (v: boolean | null | undefined): string => {
    if (v === true) return "yes";
    if (v === false) return "no";
    return "default";
  };

  const parseTriBool = (v: string): boolean | null => {
    if (v === "yes") return true;
    if (v === "no") return false;
    return null;
  };

  const fpsSelectValue = (() => {
    if (!operation.frame_rate_override) return "none";
    const key = `${operation.frame_rate_override.num}/${operation.frame_rate_override.den}`;
    return FPS_PRESETS.some((p) => p.value === key) ? key : "custom";
  })();

  const handleAutoCrop = async () => {
    const res = await onDetectCrop(selectedRow.sourceInputIndex);
    if (!res) return;
    if (action.op === "process_hdr" && (action.mode === "convert_dv7_to81" || action.mode === "inject_rpu")) {
      updateAction({
        ...action,
        crop_rpu: true,
        explicit_crop: res.crop,
      });
    } else if (action.op === "process_hdr" && action.mode === "bake_dv7_fel_to81") {
      updateAction({
        ...action,
        crop: { mode: "manual", ...res.crop },
      });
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
                        track.language,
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
                      <option value="hdr:convert_dv7_to81">{t("prop.action.dv7To81")}</option>
                      <option value="hdr:bake_dv7_fel_to81">{t("prop.action.bakeDv7Fel")}</option>
                      <option value="hdr:strip_dolby_vision_to_hdr10">
                        {t("prop.action.stripDv")}
                      </option>
                      <option value="hdr:strip_hdr10_plus">
                        {t("prop.action.stripHdr10Plus")}
                      </option>
                      <option value="hdr:convert_hdr10_plus_to_dv81">
                        {t("prop.action.hdr10PlusToDv81")}
                      </option>
                      <option value="hdr:inject_rpu">{t("prop.action.injectRpu")}</option>
                      <option value="hdr:inject_hdr10_plus">
                        {t("prop.action.injectHdr10Plus")}
                      </option>
                      <option value="hdr:extract_rpu_only">
                        {t("prop.action.extractRpuOnly")}
                      </option>
                      <option value="hdr:demux_dv_layers">{t("prop.action.demuxDvLayers")}</option>
                      <option value="transcode_video">{t("prop.action.transcodeVideo")}</option>
                    </>
                  )}
                  {track.kind === "audio" && (
                    <>
                      <option value="transcode_audio">{t("prop.action.transcodeAudio")}</option>
                      <option value="extract_audio_core">
                        {t("prop.action.extractAudioCore")}
                      </option>
                    </>
                  )}
                  {track.kind === "subtitle" && (
                    <option value="ocr_subtitle">{t("prop.action.ocrSubtitle")}</option>
                  )}
                </select>
              </div>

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
                <label className="prop-label">{t("prop.languageIso")}</label>
                <input
                  type="text"
                  list="nexmux-lang-codes"
                  value={operation.override_language ?? ""}
                  placeholder={track.language ?? t("prop.noChangePlaceholder")}
                  onChange={(e) =>
                    updateOperation({
                      override_language: e.target.value ? e.target.value : null,
                    })
                  }
                />
                <datalist id="nexmux-lang-codes">
                  <option value="ita">ita</option>
                  <option value="eng">eng</option>
                  <option value="spa">spa</option>
                  <option value="fra">fra</option>
                  <option value="por">por</option>
                  <option value="zho">zho</option>
                  <option value="deu">deu</option>
                  <option value="rus">rus</option>
                  <option value="jpn">jpn</option>
                  <option value="und">und</option>
                </datalist>
              </div>

              {track.kind !== "chapters" && (
                <>
                  <div className="prop-row">
                    <label className="prop-label">{t("prop.defaultTrack")}</label>
                    <select
                      value={triBoolValue(operation.set_default)}
                      onChange={(e) => updateOperation({ set_default: parseTriBool(e.target.value) })}
                    >
                      <option value="default">
                        {t("prop.originalBool", {
                          val: track.is_default ? t("common.yes") : t("common.no"),
                        })}
                      </option>
                      <option value="yes">{t("common.yes")}</option>
                      <option value="no">{t("common.no")}</option>
                    </select>
                  </div>

                  <div className="prop-row">
                    <label className="prop-label">{t("prop.forcedTrack")}</label>
                    <select
                      value={triBoolValue(operation.set_forced)}
                      onChange={(e) => updateOperation({ set_forced: parseTriBool(e.target.value) })}
                    >
                      <option value="default">
                        {t("prop.originalBool", {
                          val: track.is_forced ? t("common.yes") : t("common.no"),
                        })}
                      </option>
                      <option value="yes">{t("common.yes")}</option>
                      <option value="no">{t("common.no")}</option>
                    </select>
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

        {/* Section 2: Timestamps and default duration */}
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

        {/* Section 3: HDR / Dolby Vision */}
        {action.op === "process_hdr" && (
          <div className="prop-section">
            <button className="prop-section-toggle" onClick={() => toggle("hdr")}>
              {openSections.hdr ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              <span>{t("prop.section.hdr")}</span>
            </button>
            {openSections.hdr && (
              <div className="prop-section-body">
                {(action.mode === "convert_dv7_to81" || action.mode === "inject_rpu") && (
                  <>
                    {action.mode === "inject_rpu" && (
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.rpuSource")}</label>
                        <select
                          value={action.rpu_input_index}
                          onChange={(e) =>
                            updateAction({
                              ...action,
                              rpu_input_index: Number.parseInt(e.target.value, 10) || 0,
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

                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={action.crop_rpu}
                        onChange={(e) =>
                          updateAction({ ...action, crop_rpu: e.target.checked })
                        }
                      />
                      <span>{t("prop.cropRpuL5")}</span>
                    </label>

                    <div className="prop-inline" style={{ justifyContent: "space-between" }}>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={action.explicit_crop != null}
                          onChange={(e) =>
                            updateAction({
                              ...action,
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

                    {action.explicit_crop && (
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
                              value={action.explicit_crop?.[side] ?? 0}
                              onChange={(e) =>
                                updateAction({
                                  ...action,
                                  explicit_crop: {
                                    top: action.explicit_crop?.top ?? 0,
                                    bottom: action.explicit_crop?.bottom ?? 0,
                                    left: action.explicit_crop?.left ?? 0,
                                    right: action.explicit_crop?.right ?? 0,
                                    [side]: Math.max(0, Number.parseInt(e.target.value, 10) || 0),
                                  },
                                })
                              }
                            />
                          </div>
                        ))}
                      </div>
                    )}

                    {action.mode === "convert_dv7_to81" &&
                      track.details.type === "video" &&
                      track.details.hdr.dolby_vision?.profile === "profile7" && (
                        <div style={{ display: "flex", flexDirection: "column", gap: 6, marginTop: 4 }}>
                          <button
                            className="btn btn-sm"
                            disabled={isBusy || felCheckBusy}
                            onClick={async () => {
                              const srcPath = sources[selectedRow.sourceInputIndex]?.path;
                              if (!srcPath) return;
                              setFelCheckBusy(true);
                              setFelCheckError(null);
                              try {
                                const res = await ipcApi.inspectDvFel(srcPath, false, false);
                                setFelCheckResult(res);
                              } catch (err) {
                                setFelCheckError(err instanceof Error ? err.message : String(err));
                              } finally {
                                setFelCheckBusy(false);
                              }
                            }}
                          >
                            <ShieldAlert size={13} />
                            <span>
                              {felCheckBusy ? t("info.felChecking") : t("info.checkComplexFel")}
                            </span>
                          </button>
                          {felCheckError && <div className="alert-box warn">{felCheckError}</div>}
                          {felCheckResult &&
                            felCheckResult.classification === "complex_fel" && (
                              <div className="alert-box warn">
                                <div style={{ fontSize: 12 }}>{felCheckResult.summary}</div>
                                <button
                                  className="btn btn-sm btn-primary"
                                  style={{ marginTop: 6 }}
                                  onClick={() => {
                                    const { backend, gpuDeviceId } =
                                      getPreferredFelBakeBackend(hardware);
                                    updateAction({
                                      op: "process_hdr",
                                      mode: "bake_dv7_fel_to81",
                                      backend,
                                      gpu_device_id: gpuDeviceId,
                                      quality: 18,
                                      preset: getDefaultFelBakePreset(backend),
                                      crop: { mode: "auto_hw" },
                                      use_vs_resizer: true,
                                    });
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

                {action.mode === "bake_dv7_fel_to81" && (
                  <>
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.fel.backend")}</label>
                      <select
                        value={action.backend}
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
                          updateAction({
                            ...action,
                            backend: nextBe,
                            gpu_device_id: matchingGpu,
                            preset: getDefaultFelBakePreset(nextBe),
                          });
                        }}
                      >
                        <option value="nv_enc_c">
                          NVEncC64 (NVIDIA){hardware?.nvencc_available ? " ✓" : ""}
                        </option>
                        <option value="qsv_enc_c">
                          QSVEncC64 (Intel){hardware?.qsvencc_available ? " ✓" : ""}
                        </option>
                        <option value="vce_enc_c">
                          VCEEncC64 (AMD){hardware?.vceencc_available ? " ✓" : ""}
                        </option>
                        <option value="x265">libx265 (CPU)</option>
                      </select>
                    </div>

                    <div className="prop-grid-2">
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.fel.quality")}</label>
                        <input
                          type="number"
                          min={0}
                          max={51}
                          step={0.5}
                          value={action.quality}
                          onChange={(e) =>
                            updateAction({
                              ...action,
                              quality: Math.max(0, Math.min(51, Number.parseFloat(e.target.value) || 18)),
                            })
                          }
                        />
                      </div>
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.fel.preset")}</label>
                        <select
                          value={action.preset ?? getDefaultFelBakePreset(action.backend)}
                          onChange={(e) => updateAction({ ...action, preset: e.target.value })}
                        >
                          {getFelBakePresets(action.backend).map((p) => (
                            <option key={p} value={p}>
                              {p}
                            </option>
                          ))}
                        </select>
                      </div>
                    </div>

                    <div className="prop-row">
                      <label className="prop-label">{t("prop.blackBarCrop")}</label>
                      <div className="prop-inline">
                        <select
                          style={{ flex: 1 }}
                          value={action.crop.mode === "auto_cuda" ? "auto_hw" : action.crop.mode}
                          onChange={(e) => {
                            const m = e.target.value;
                            updateAction({
                              ...action,
                              crop:
                                m === "manual"
                                  ? { mode: "manual", top: 0, bottom: 0, left: 0, right: 0 }
                                  : m === "auto_hw"
                                    ? { mode: "auto_hw" }
                                    : { mode: "none" },
                            });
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

                    {action.crop.mode === "manual" && (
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

                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={action.use_vs_resizer}
                        onChange={(e) =>
                          updateAction({ ...action, use_vs_resizer: e.target.checked })
                        }
                      />
                      <span>{t("prop.fel.useVsResizer")}</span>
                    </label>
                  </>
                )}

                {action.mode === "inject_hdr10_plus" && (
                  <div className="prop-row">
                    <label className="prop-label">{t("prop.hdr10PlusJsonSource")}</label>
                    <select
                      value={action.json_input_index}
                      onChange={(e) =>
                        updateAction({
                          ...action,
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

                {action.mode === "extract_rpu_only" && (
                  <>
                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={action.convert_to_81}
                        onChange={(e) =>
                          updateAction({ ...action, convert_to_81: e.target.checked })
                        }
                      />
                      <span>{t("prop.convertRpuTo81")}</span>
                    </label>
                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={action.crop_rpu}
                        onChange={(e) =>
                          updateAction({ ...action, crop_rpu: e.target.checked })
                        }
                      />
                      <span>{t("prop.zeroCropL5")}</span>
                    </label>
                  </>
                )}

                {action.mode === "demux_dv_layers" && (
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={action.include_el}
                      onChange={(e) =>
                        updateAction({ ...action, include_el: e.target.checked })
                      }
                    />
                    <span>{t("prop.includeEl")}</span>
                  </label>
                )}

                {(action.mode === "strip_dolby_vision_to_hdr10" ||
                  action.mode === "strip_hdr10_plus" ||
                  action.mode === "convert_hdr10_plus_to_dv81") && (
                  <div style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                    {t("prop.losslessRamPipeNote")}
                  </div>
                )}
              </div>
            )}
          </div>
        )}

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
                      const matchingGpu = hardware?.gpus?.find(
                        (g) => (g.vendor ?? "nvidia") === nextVendor
                      );
                      updateAction({
                        ...action,
                        backend: nextBackend,
                        preset: getDefaultPresetForBackend(nextBackend),
                        gpu_device_id: matchingGpu ? matchingGpu.device_id : null,
                      });
                    }}
                  >
                    <optgroup label="NVIDIA (GeForce / RTX / Quadro)">
                      <option value="nv_enc_c">{t("prop.nvenccRecommended")}</option>
                      <option value="ffmpeg_nvenc">FFmpeg NVENC</option>
                    </optgroup>
                    <optgroup label="Intel (Arc / QuickSync)">
                      <option value="qsv_enc_c">{t("prop.qsvenccRecommended")}</option>
                      <option value="ffmpeg_qsv">FFmpeg QSV</option>
                    </optgroup>
                    <optgroup label="AMD (Radeon / VCN)">
                      <option value="vce_enc_c">{t("prop.vceenccRecommended")}</option>
                      <option value="ffmpeg_amf">FFmpeg AMF</option>
                    </optgroup>
                  </select>
                </div>

                {(() => {
                  const vendor = getVendorForBackend(action.backend);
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
                      const curGpu = (hardware?.gpus ?? []).find(
                        (g) =>
                          (g.vendor ?? "nvidia") === curVendor &&
                          (action.gpu_device_id == null || g.device_id === action.gpu_device_id)
                      );
                      if (
                        hardware &&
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
                        const bestGpu = (hardware.gpus ?? []).find(
                          (g) =>
                            (g.vendor ?? "nvidia") === bestVendor &&
                            (best.gpuDeviceId == null || g.device_id === best.gpuDeviceId)
                        );
                        if (bestGpu && gpuSupportsCodecEncode(bestGpu, nextCodec, action.bit_depth)) {
                          updateAction({
                            ...action,
                            codec: nextCodec,
                            backend: best.backend,
                            gpu_device_id: best.gpuDeviceId,
                            preset: getDefaultPresetForBackend(best.backend),
                          });
                          return;
                        }
                      }
                      updateAction({ ...action, codec: nextCodec });
                    }}
                  >
                    <option value="hevc">HEVC (H.265)</option>
                    <option value="av1">AV1</option>
                    <option value="h264">H.264 (AVC)</option>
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
                    onChange={(e) =>
                      updateAction({
                        ...action,
                        rate_control:
                          e.target.value === "constant_quality"
                            ? { type: "constant_quality", value: 20 }
                            : { type: "average_bitrate", kbps: 18000 },
                      })
                    }
                  >
                    <option value="constant_quality">{t("prop.rc.cq")}</option>
                    <option value="average_bitrate">{t("prop.rc.abr")}</option>
                  </select>
                </div>

                <div className="prop-row">
                  <label className="prop-label">
                    {action.rate_control.type === "constant_quality"
                      ? action.backend === "qsv_enc_c" || action.backend === "ffmpeg_qsv"
                        ? t("prop.qsvQuality")
                        : action.backend === "vce_enc_c" || action.backend === "ffmpeg_amf"
                          ? t("prop.cqpQuality")
                          : t("prop.qvbrValue")
                      : t("prop.bitrateKbps")}
                  </label>
                  <input
                    type="number"
                    min={1}
                    value={
                      action.rate_control.type === "constant_quality"
                        ? action.rate_control.value
                        : action.rate_control.kbps
                    }
                    onChange={(e) => {
                      const val = Number.parseFloat(e.target.value) || 20;
                      updateAction({
                        ...action,
                        rate_control:
                          action.rate_control.type === "constant_quality"
                            ? { type: "constant_quality", value: val }
                            : { type: "average_bitrate", kbps: Math.round(val) },
                      });
                    }}
                  />
                </div>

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
                        const curVendor = getVendorForBackend(action.backend);
                        const curGpu = (hardware.gpus ?? []).find(
                          (g) =>
                            (g.vendor ?? "nvidia") === curVendor &&
                            (action.gpu_device_id == null || g.device_id === action.gpu_device_id)
                        );
                        const isStandalone =
                          action.backend === "nv_enc_c" ||
                          action.backend === "qsv_enc_c" ||
                          action.backend === "vce_enc_c";
                        if (!isStandalone || (curGpu && !curGpu.supports_dynamic_hdr_encode)) {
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
                            });
                            return;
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

        {/* Section 6: Subtitle OCR */}
        {action.op === "ocr_subtitle" && (
          <div className="prop-section">
            <button className="prop-section-toggle" onClick={() => toggle("sub_ocr")}>
              {openSections.sub_ocr ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              <span>{t("prop.section.subOcr")}</span>
            </button>
            {openSections.sub_ocr && (() => {
              const normalizedOcrLang = normalizeOcrLanguageCode(action.language);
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
                      <option value="web_vtt">WebVTT (.vtt)</option>
                    </select>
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
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={action.fix_common_errors}
                      onChange={(e) =>
                        updateAction({ ...action, fix_common_errors: e.target.checked })
                      }
                    />
                    <span>{t("prop.ocrFixErrors")}</span>
                  </label>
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
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
});
