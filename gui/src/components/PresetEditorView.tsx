import React, { useState } from "react";
import { Plus, Save, Trash2 } from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import { ClampedNumberInput } from "./ClampedNumberInput";
import {
  clampQualityToRange,
  extractErrorMessage,
  getAvailableFelBakeBackends,
  getAvailableVideoBackendGroups,
  getFelQualityRange,
  getVideoQualityRange,
  isFfmpegNvencAvailable,
  withRangeLabel,
} from "../utils/format";
import type {
  ContainerFormat,
  CustomAudioRule,
  CustomDvRule,
  CustomHdr10PlusRule,
  CustomPresetSpec,
  CustomSubtitleRule,
  CustomVideoRule,
  DvConvertTargetProfile,
  FelBakeEncoderBackend,
  HardwareCapabilities,
  Hdr10PlusPeakSource,
  Mp4DvMuxerMode,
  OcrEngineKind,
  PresetInfo,
  TargetAudioCodec,
  TargetSubtitleFormat,
  TargetVideoCodec,
  VideoEncoderBackend,
} from "../types/ipc";

function normalizeCustomVideoRule(rule: CustomVideoRule): CustomVideoRule {
  switch (rule.rule) {
    case "convert_dv7_to81":
      return {
        rule: "advanced_hdr",
        dolby_vision: {
          dv_rule: "convert_profile",
          target_profile: "profile81_lossless",
          crop_rpu: rule.crop_rpu ?? true,
        },
        hdr10_plus: { hdr10p_rule: "keep" },
      };
    case "bake_dv7_fel_to81":
      return {
        rule: "advanced_hdr",
        dolby_vision: {
          dv_rule: "bake_dv7_fel_to81",
          backend: rule.backend ?? null,
          quality: rule.quality ?? 18,
          preset: rule.preset ?? null,
          auto_crop: rule.auto_crop ?? true,
          use_vs_resizer: rule.use_vs_resizer ?? true,
        },
        hdr10_plus: { hdr10p_rule: "keep" },
      };
    case "strip_dv_to_hdr10":
      return {
        rule: "advanced_hdr",
        dolby_vision: { dv_rule: "strip" },
        hdr10_plus: { hdr10p_rule: "keep" },
      };
    case "strip_hdr10_plus":
      return {
        rule: "advanced_hdr",
        dolby_vision: { dv_rule: "keep" },
        hdr10_plus: { hdr10p_rule: "strip" },
      };
    case "convert_hdr10_plus_to_dv81":
      return {
        rule: "advanced_hdr",
        dolby_vision: { dv_rule: "keep" },
        hdr10_plus: {
          hdr10p_rule: "convert_to_dv81",
          peak_source: "histogram",
          drop_hdr10_plus_after: false,
        },
      };
    default:
      return rule;
  }
}

interface PresetEditorViewProps {
  presets: PresetInfo[];
  hardware: HardwareCapabilities | null;
  onPresetsChanged: () => Promise<void>;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

export const PresetEditorView: React.FC<PresetEditorViewProps> = ({
  presets,
  hardware,
  onPresetsChanged,
  onNotify,
}) => {
  const { t, localeMeta, translatePreset } = useI18n();

  const createEmptyCustomPreset = (): CustomPresetSpec => ({
    id: "my_custom_preset",
    name: t("presetEditor.defaultName"),
    description: t("presetEditor.defaultDesc"),
    target_hint: t("presetEditor.defaultHint"),
    target_container: "matroska",
    is_demux: false,
    preferred_languages: localeMeta.defaultMediaLanguages
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean),
    video_rule: {
      rule: "advanced_hdr",
      dolby_vision: {
        dv_rule: "convert_profile",
        target_profile: "profile81_lossless",
        crop_rpu: true,
      },
      hdr10_plus: { hdr10p_rule: "keep" },
    },
    audio_rule: {
      rule: "keep_preferred_convert_dts",
      target_codec: "eac3",
      bitrate_kbps: 1536,
    },
    subtitle_rule: { rule: "keep_preferred_text_only" },
    keep_chapters: true,
    keep_attachments: false,
    drop_commentary: true,
    verify_output: true,
    demux_extract_rpu: false,
    demux_extract_bl: false,
    demux_extract_el: false,
    demux_extract_hdr10_plus: false,
    mp4_faststart: false,
    mp4_dv_muxer: "mp4_box",
  });

  const [draft, setDraft] = useState<CustomPresetSpec>(() => createEmptyCustomPreset());
  const [langText, setLangText] = useState(() => localeMeta.defaultMediaLanguages);
  const [busy, setBusy] = useState(false);

  const loadPresetForEdit = async (preset: PresetInfo) => {
    if (!preset.is_custom) {
      onNotify("info", t("presetEditor.builtInProtected"));
      return;
    }
    setBusy(true);
    try {
      const spec = await ipcApi.getCustomPreset(preset.id);
      if (spec) {
        setDraft({
          ...spec,
          video_rule: normalizeCustomVideoRule(spec.video_rule),
        });
        setLangText((spec.preferred_languages ?? ["eng"]).join(", "));
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setBusy(false);
    }
  };

  const handleSave = async () => {
    const cleanId = draft.id.trim().toLowerCase();
    if (!/^[a-z0-9_-]{1,64}$/.test(cleanId)) {
      onNotify("error", t("presetEditor.invalidId"));
      return;
    }
    setBusy(true);
    try {
      const toSave: CustomPresetSpec = {
        ...draft,
        id: cleanId,
        preferred_languages: langText
          .split(",")
          .map((s) => s.trim().toLowerCase())
          .filter(Boolean),
      };
      await ipcApi.saveCustomPreset(toSave);
      await onPresetsChanged();
      onNotify("success", t("presetEditor.savedSuccess", { id: cleanId }));
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setBusy(false);
    }
  };

  const handleDelete = async (presetId: string) => {
    setBusy(true);
    try {
      const res = await ipcApi.deleteCustomPreset(presetId);
      if (res.deleted) {
        await onPresetsChanged();
        onNotify("success", t("presetEditor.deletedSuccess", { id: presetId }));
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="view-page" style={{ flexDirection: "row" }}>
      {/* Preset list on the left */}
      <div className="panel-box" style={{ width: 370, minWidth: 320 }}>
        <div className="panel-header">
          <span>{t("presetEditor.smartPresetsCount", { count: presets.length })}</span>
          <button
            className="btn btn-sm"
            onClick={() => {
              const fresh = createEmptyCustomPreset();
              setDraft(fresh);
              setLangText(localeMeta.defaultMediaLanguages);
            }}
          >
            <Plus size={13} />
            <span>{t("presetEditor.newCustom")}</span>
          </button>
        </div>
        <div className="table-scroll">
          <table className="data-table">
            <thead>
              <tr>
                <th>{t("presetEditor.col.preset")}</th>
                <th>{t("presetEditor.col.type")}</th>
                <th style={{ width: 42 }} />
              </tr>
            </thead>
            <tbody>
              {presets.map((rawPreset) => {
                const p = translatePreset(rawPreset);
                return (
                  <tr
                    key={p.id}
                    className={draft.id === p.id ? "selected" : ""}
                    onClick={() => void loadPresetForEdit(p)}
                  >
                    <td>
                      <div style={{ fontWeight: 600 }}>{p.name}</div>
                      <div className="mono" style={{ fontSize: 11, color: "var(--text-muted)" }}>
                        {p.id}
                      </div>
                    </td>
                    <td>
                      <span className={`badge ${p.is_custom ? "badge-dv" : "badge-info"}`}>
                        {p.is_custom ? "CUSTOM" : "BUILT-IN"}
                      </span>
                    </td>
                    <td onClick={(e) => e.stopPropagation()}>
                      {p.is_custom && (
                        <button
                          className="btn btn-sm btn-icon"
                          disabled={busy}
                          title={t("presetEditor.deleteCustomTooltip")}
                          onClick={() => void handleDelete(p.id)}
                        >
                          <Trash2 size={13} />
                        </button>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>

      {/* CustomPresetSpec editor on the right */}
      <div className="panel-box" style={{ flex: 1 }}>
        <div className="panel-header">
          <span>{t("presetEditor.editorTitle")}</span>
          <button className="btn btn-sm btn-primary" disabled={busy} onClick={handleSave}>
            <Save size={13} />
            <span>{t("presetEditor.savePreset")}</span>
          </button>
        </div>

        <div className="properties-scroll" style={{ padding: 12 }}>
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div className="prop-grid-2">
              <div className="prop-row">
                <label className="prop-label">{t("presetEditor.idSlug")}</label>
                <input
                  type="text"
                  className="mono"
                  value={draft.id}
                  onChange={(e) => setDraft({ ...draft, id: e.target.value })}
                />
              </div>
              <div className="prop-row">
                <label className="prop-label">{t("presetEditor.visibleName")}</label>
                <input
                  type="text"
                  value={draft.name}
                  onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                />
              </div>
              <div className="prop-row">
                <label className="prop-label">{t("presetEditor.targetHint")}</label>
                <input
                  type="text"
                  value={draft.target_hint ?? ""}
                  onChange={(e) => setDraft({ ...draft, target_hint: e.target.value })}
                />
              </div>
              <div className="prop-row">
                <label className="prop-label">{t("presetEditor.preferredLanguages")}</label>
                <input
                  type="text"
                  value={langText}
                  onChange={(e) => setLangText(e.target.value)}
                />
              </div>
            </div>

            <div className="prop-row">
              <label className="prop-label">{t("presetEditor.description")}</label>
              <input
                type="text"
                value={draft.description}
                onChange={(e) => setDraft({ ...draft, description: e.target.value })}
              />
            </div>

            <div className="prop-grid-2">
              <label className="prop-inline">
                <input
                  type="checkbox"
                  checked={Boolean(draft.is_demux)}
                  onChange={(e) => setDraft({ ...draft, is_demux: e.target.checked })}
                />
                <span>{t("presetEditor.demuxMode")}</span>
              </label>

              {!draft.is_demux && (
                <div className="prop-row">
                  <label className="prop-label">{t("presetEditor.outputContainer")}</label>
                  <select
                    value={draft.target_container ?? "matroska"}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        target_container: e.target.value as ContainerFormat,
                      })
                    }
                  >
                    <option value="matroska">Matroska (.mkv)</option>
                    <option value="mp4">MP4 (.mp4)</option>
                    <option value="mpeg_ts">MPEG-TS (.ts)</option>
                    <option value="m2ts">M2TS (.m2ts)</option>
                    <option value="web_m">WebM (.webm)</option>
                    <option value="mov">MOV (.mov)</option>
                  </select>
                </div>
              )}
            </div>

            {!draft.is_demux &&
              (draft.target_container === "mp4" || draft.target_container === "mov") && (
                <div className="prop-grid-2" style={{ marginTop: 6 }}>
                  {draft.target_container === "mp4" && (
                    <div className="prop-row" title={t("mux.mp4DvMuxerTooltip")}>
                      <label className="prop-label">{t("mux.mp4DvMuxer")}</label>
                      <select
                        value={draft.mp4_dv_muxer ?? "mp4_box"}
                        onChange={(e) =>
                          setDraft({
                            ...draft,
                            mp4_dv_muxer: e.target.value as Mp4DvMuxerMode,
                          })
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
                      checked={Boolean(draft.mp4_faststart)}
                      onChange={(e) =>
                        setDraft({ ...draft, mp4_faststart: e.target.checked })
                      }
                    />
                    <span>{t("mux.mp4Faststart")}</span>
                  </label>
                </div>
              )}

            {/* Video Rule */}
            <div className="prop-section">
              <div className="prop-section-toggle">{t("presetEditor.videoRule")}</div>
              <div className="prop-section-body">
                <div className="prop-row">
                  <label className="prop-label">{t("presetEditor.videoAction")}</label>
                  <select
                    value={normalizeCustomVideoRule(draft.video_rule).rule}
                    onChange={(e) => {
                      const r = e.target.value;
                      let video_rule: CustomVideoRule;
                      switch (r) {
                        case "copy":
                          video_rule = { rule: "copy" };
                          break;
                        case "drop":
                          video_rule = { rule: "drop" };
                          break;
                        case "advanced_hdr":
                          video_rule = {
                            rule: "advanced_hdr",
                            dolby_vision: {
                              dv_rule: "convert_profile",
                              target_profile: "profile81_lossless",
                              crop_rpu: true,
                            },
                            hdr10_plus: { hdr10p_rule: "keep" },
                          };
                          break;
                        case "transcode_gpu":
                          video_rule = {
                            rule: "transcode_gpu",
                            backend: null,
                            codec: "hevc",
                            bit_depth: 10,
                            quality: 20,
                            preset: null,
                            preserve_dynamic_hdr: true,
                            auto_crop: true,
                          };
                          break;
                        case "transcode_nv_enc_c":
                          video_rule = {
                            rule: "transcode_nv_enc_c",
                            codec: "hevc",
                            bit_depth: 10,
                            qvbr: 20,
                            preset: "P6",
                            preserve_dynamic_hdr: true,
                            auto_crop: true,
                          };
                          break;
                        default:
                          video_rule = { rule: "copy" };
                          break;
                      }
                      setDraft({ ...draft, video_rule });
                    }}
                  >
                    <option value="copy">{t("presetEditor.video.copy")}</option>
                    <option value="drop">{t("presetEditor.video.drop")}</option>
                    <option value="advanced_hdr">{t("prop.action.advancedHdr")}</option>
                    <option value="transcode_gpu">{t("presetEditor.video.gpu")}</option>
                    {draft.video_rule.rule === "transcode_nv_enc_c" && (
                      <option value="transcode_nv_enc_c">{t("presetEditor.video.nvencc")}</option>
                    )}
                  </select>
                </div>

                {(() => {
                  const normRule = normalizeCustomVideoRule(draft.video_rule);
                  if (normRule.rule !== "advanced_hdr") return null;
                  const dvRule: CustomDvRule = normRule.dolby_vision ?? { dv_rule: "keep" };
                  const h10pRule: CustomHdr10PlusRule =
                    normRule.hdr10_plus ?? { hdr10p_rule: "keep" };
                  const h10pConverting = h10pRule.hdr10p_rule === "convert_to_dv81";
                  const dvSelect =
                    dvRule.dv_rule === "bake_dv7_fel_to81" ? "convert_profile" : dvRule.dv_rule;
                  const profileSelect =
                    dvRule.dv_rule === "bake_dv7_fel_to81"
                      ? "bake_dv7_fel_to81"
                      : dvRule.dv_rule === "convert_profile"
                        ? dvRule.target_profile ?? "profile81_lossless"
                        : "profile81_lossless";
                  const setAdv = (nextDv: CustomDvRule, nextH10p: CustomHdr10PlusRule) =>
                    setDraft({
                      ...draft,
                      video_rule: {
                        rule: "advanced_hdr",
                        dolby_vision: nextDv,
                        hdr10_plus: nextH10p,
                      },
                    });

                  return (
                    <>
                      <div className={`hdr-subgroup ${h10pConverting ? "is-disabled" : ""}`}>
                        <div className="hdr-subgroup-title">{t("prop.hdr.dvGroupTitle")}</div>
                        <div className="prop-row">
                          <label className="prop-label">{t("prop.hdr.dvAction")}</label>
                          <select
                            value={dvSelect}
                            disabled={h10pConverting}
                            onChange={(e) => {
                              const mode = e.target.value;
                              if (mode === "strip") {
                                setAdv({ dv_rule: "strip" }, h10pRule);
                              } else if (mode === "convert_profile") {
                                setAdv(
                                  {
                                    dv_rule: "convert_profile",
                                    target_profile: "profile81_lossless",
                                    crop_rpu: true,
                                  },
                                  h10pRule
                                );
                              } else {
                                setAdv({ dv_rule: "keep" }, h10pRule);
                              }
                            }}
                          >
                            <option value="keep">{t("prop.hdr.keepOriginal")}</option>
                            <option value="strip">{t("prop.hdr.dvStrip")}</option>
                            <option value="convert_profile">{t("prop.hdr.dvConvert")}</option>
                          </select>
                        </div>

                        {h10pConverting && (
                          <div style={{ fontSize: 11, color: "var(--text-muted)" }}>
                            {t("prop.hdr.dvLockedByHdr10p")}
                          </div>
                        )}

                        {(dvRule.dv_rule === "convert_profile" ||
                          dvRule.dv_rule === "bake_dv7_fel_to81") && (
                          <>
                            <div className="prop-row">
                              <label className="prop-label">{t("prop.hdr.targetProfile")}</label>
                              <select
                                value={profileSelect}
                                onChange={(e) => {
                                  const target = e.target.value;
                                  if (target === "bake_dv7_fel_to81") {
                                    setAdv(
                                      {
                                        dv_rule: "bake_dv7_fel_to81",
                                        backend: null,
                                        quality: 18,
                                        preset: null,
                                        auto_crop: true,
                                        use_vs_resizer: true,
                                      },
                                      h10pRule
                                    );
                                  } else {
                                    setAdv(
                                      {
                                        dv_rule: "convert_profile",
                                        target_profile: target as DvConvertTargetProfile,
                                        crop_rpu:
                                          dvRule.dv_rule === "convert_profile"
                                            ? dvRule.crop_rpu ?? true
                                            : true,
                                      },
                                      h10pRule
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

                            {dvRule.dv_rule === "convert_profile" && (
                              <label className="prop-inline">
                                <input
                                  type="checkbox"
                                  checked={dvRule.crop_rpu ?? true}
                                  onChange={(e) =>
                                    setAdv({ ...dvRule, crop_rpu: e.target.checked }, h10pRule)
                                  }
                                />
                                <span>{t("prop.applyCropL5Rpu")}</span>
                              </label>
                            )}

                            {dvRule.dv_rule === "bake_dv7_fel_to81" && (() => {
                              const felRange = getFelQualityRange(dvRule.backend ?? null);
                              return (
                                <>
                                  <div className="prop-grid-2">
                                    <div className="prop-row">
                                      <label className="prop-label">{t("prop.fel.backend")}</label>
                                      <select
                                        value={dvRule.backend ?? ""}
                                        onChange={(e) => {
                                          const nextBe =
                                            e.target.value === ""
                                              ? null
                                              : (e.target.value as FelBakeEncoderBackend);
                                          const nextRange = getFelQualityRange(nextBe);
                                          setAdv(
                                            {
                                              ...dvRule,
                                              backend: nextBe,
                                              preset: null,
                                              quality: clampQualityToRange(
                                                dvRule.quality ?? nextRange.defaultValue,
                                                nextRange
                                              ),
                                            },
                                            h10pRule
                                          );
                                        }}
                                      >
                                        {(() => {
                                          const avail = getAvailableFelBakeBackends(
                                            hardware,
                                            dvRule.backend
                                          );
                                          return (
                                            <>
                                              <option value="">
                                                {t("presetEditor.gpuBackendAuto")}
                                              </option>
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
                                    <div className="prop-row">
                                      <label className="prop-label">
                                        {withRangeLabel(
                                          t("prop.fel.quality"),
                                          felRange.min,
                                          felRange.max
                                        )}
                                      </label>
                                      <ClampedNumberInput
                                        value={dvRule.quality ?? felRange.defaultValue}
                                        min={felRange.min}
                                        max={felRange.max}
                                        step={felRange.step}
                                        integer={felRange.integerOnly}
                                        fallback={felRange.defaultValue}
                                        onCommit={(next) =>
                                          setAdv({ ...dvRule, quality: next }, h10pRule)
                                        }
                                      />
                                    </div>
                                  </div>
                                  <div className="prop-inline" style={{ gap: 16 }}>
                                    <label className="prop-inline">
                                      <input
                                        type="checkbox"
                                        checked={dvRule.auto_crop ?? true}
                                        onChange={(e) =>
                                          setAdv(
                                            { ...dvRule, auto_crop: e.target.checked },
                                            h10pRule
                                          )
                                        }
                                      />
                                      <span>{t("prop.crop.autoHw")}</span>
                                    </label>
                                    <label className="prop-inline">
                                      <input
                                        type="checkbox"
                                        checked={dvRule.use_vs_resizer ?? true}
                                        onChange={(e) =>
                                          setAdv(
                                            { ...dvRule, use_vs_resizer: e.target.checked },
                                            h10pRule
                                          )
                                        }
                                      />
                                      <span>{t("prop.fel.useVsResizer")}</span>
                                    </label>
                                  </div>
                                </>
                              );
                            })()}
                          </>
                        )}
                      </div>

                      <div className="hdr-subgroup">
                        <div className="hdr-subgroup-title">{t("prop.hdr.hdr10pGroupTitle")}</div>
                        <div className="prop-row">
                          <label className="prop-label">{t("prop.hdr.hdr10pAction")}</label>
                          <select
                            value={h10pRule.hdr10p_rule}
                            onChange={(e) => {
                              const mode = e.target.value;
                              if (mode === "convert_to_dv81") {
                                setAdv(
                                  { dv_rule: "keep" },
                                  {
                                    hdr10p_rule: "convert_to_dv81",
                                    peak_source: "histogram",
                                    drop_hdr10_plus_after: false,
                                  }
                                );
                              } else if (mode === "strip") {
                                setAdv(dvRule, { hdr10p_rule: "strip" });
                              } else {
                                setAdv(dvRule, { hdr10p_rule: "keep" });
                              }
                            }}
                          >
                            <option value="keep">{t("prop.hdr.keepOriginal")}</option>
                            <option value="strip">{t("prop.hdr.hdr10pStrip")}</option>
                            <option value="convert_to_dv81">
                              {t("prop.action.hdr10PlusToDv81")}
                            </option>
                          </select>
                        </div>

                        {h10pRule.hdr10p_rule === "convert_to_dv81" && (
                          <>
                            <div className="prop-row">
                              <label className="prop-label">{t("prop.hdr.peakSource")}</label>
                              <select
                                value={h10pRule.peak_source ?? "histogram"}
                                onChange={(e) =>
                                  setAdv(dvRule, {
                                    ...h10pRule,
                                    peak_source: e.target.value as Hdr10PlusPeakSource,
                                  })
                                }
                              >
                                <option value="histogram">{t("prop.hdr.peakHistogram")}</option>
                                <option value="histogram99">
                                  {t("prop.hdr.peakHistogram99")}
                                </option>
                                <option value="max_scl">{t("prop.hdr.peakMaxScl")}</option>
                                <option value="max_scl_luminance">
                                  {t("prop.hdr.peakMaxSclLum")}
                                </option>
                              </select>
                            </div>
                            <label className="prop-inline">
                              <input
                                type="checkbox"
                                checked={Boolean(h10pRule.drop_hdr10_plus_after)}
                                onChange={(e) =>
                                  setAdv(dvRule, {
                                    ...h10pRule,
                                    drop_hdr10_plus_after: e.target.checked,
                                  })
                                }
                              />
                              <span>{t("prop.hdr.dropHdr10pAfter")}</span>
                            </label>
                          </>
                        )}
                      </div>
                    </>
                  );
                })()}

                {draft.video_rule.rule === "transcode_gpu" && (
                  <>
                    <div className="prop-row">
                      <label className="prop-label">{t("presetEditor.gpuBackend")}</label>
                      <select
                        value={draft.video_rule.backend ?? ""}
                        onChange={(e) => {
                          if (draft.video_rule.rule !== "transcode_gpu") return;
                          const nextBe =
                            e.target.value === ""
                              ? null
                              : (e.target.value as VideoEncoderBackend);
                          const nextCodec =
                            nextBe === "ffmpeg_cpu" && draft.video_rule.codec === "av1"
                              ? "hevc"
                              : draft.video_rule.codec;
                          const nextRange = getVideoQualityRange(nextBe, nextCodec);
                          setDraft({
                            ...draft,
                            video_rule: {
                              ...draft.video_rule,
                              backend: nextBe,
                              codec: nextCodec,
                              preset: null,
                              quality: clampQualityToRange(
                                draft.video_rule.quality ?? nextRange.defaultValue,
                                nextRange
                              ),
                            },
                          });
                        }}
                      >
                        {(() => {
                          const groups = getAvailableVideoBackendGroups(
                            hardware,
                            draft.video_rule.backend
                          );
                          return (
                            <>
                              <option value="">{t("presetEditor.gpuBackendAuto")}</option>
                              {groups.nvidia.nvencc && (
                                <option value="nv_enc_c">NVEncC64 (NVIDIA)</option>
                              )}
                              {groups.intel.qsvencc && (
                                <option value="qsv_enc_c">QSVEncC64 (Intel)</option>
                              )}
                              {groups.amd.vceencc && (
                                <option value="vce_enc_c">VCEEncC64 (AMD)</option>
                              )}
                              {groups.nvidia.ffmpegNvenc && (
                                <option value="ffmpeg_nvenc">
                                  FFmpeg NVENC (NVIDIA)
                                  {hardware &&
                                  !isFfmpegNvencAvailable(hardware) &&
                                  hardware.ffmpeg_nvenc_error
                                    ? " ⚠"
                                    : ""}
                                </option>
                              )}
                              {groups.intel.ffmpegQsv && (
                                <option value="ffmpeg_qsv">FFmpeg QSV (Intel)</option>
                              )}
                              {groups.amd.ffmpegAmf && (
                                <option value="ffmpeg_amf">FFmpeg AMF (AMD)</option>
                              )}
                              <option value="ffmpeg_cpu">{t("prop.ffmpegCpuPresetOption")}</option>
                            </>
                          );
                        })()}
                      </select>
                    </div>
                    {draft.video_rule.backend === "ffmpeg_nvenc" &&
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
                                  if (draft.video_rule.rule !== "transcode_gpu") return;
                                  const nextRange = getVideoQualityRange(
                                    "nv_enc_c",
                                    draft.video_rule.codec
                                  );
                                  setDraft({
                                    ...draft,
                                    video_rule: {
                                      ...draft.video_rule,
                                      backend: "nv_enc_c",
                                      preset:
                                        draft.video_rule.preset &&
                                        /^p[1-7]$/i.test(draft.video_rule.preset)
                                          ? draft.video_rule.preset.toUpperCase()
                                          : null,
                                      quality: clampQualityToRange(
                                        draft.video_rule.quality ?? nextRange.defaultValue,
                                        nextRange
                                      ),
                                    },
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
                      const vRule = draft.video_rule;
                      if (vRule.rule !== "transcode_gpu") return null;
                      const qRange = getVideoQualityRange(vRule.backend ?? null, vRule.codec);
                      return (
                        <div className="prop-grid-2">
                          <div className="prop-row">
                            <label className="prop-label">{t("presetEditor.gpuCodec")}</label>
                            <select
                              value={vRule.codec}
                              onChange={(e) => {
                                if (draft.video_rule.rule !== "transcode_gpu") return;
                                const nextCodec = e.target.value as TargetVideoCodec;
                                const nextRange = getVideoQualityRange(
                                  draft.video_rule.backend ?? null,
                                  nextCodec
                                );
                                setDraft({
                                  ...draft,
                                  video_rule: {
                                    ...draft.video_rule,
                                    codec: nextCodec,
                                    quality: clampQualityToRange(
                                      draft.video_rule.quality ?? nextRange.defaultValue,
                                      nextRange
                                    ),
                                  },
                                });
                              }}
                            >
                              <option value="hevc">
                                {vRule.backend === "ffmpeg_cpu" ? "HEVC (x265)" : "HEVC"}
                              </option>
                              {(vRule.backend !== "ffmpeg_cpu" || vRule.codec === "av1") && (
                                <option value="av1">AV1</option>
                              )}
                              <option value="h264">
                                {vRule.backend === "ffmpeg_cpu" ? "H.264 (x264)" : "H.264"}
                              </option>
                            </select>
                          </div>
                          <div className="prop-row">
                            <label className="prop-label">
                              {withRangeLabel(t("presetEditor.quality"), qRange.min, qRange.max)}
                            </label>
                            <ClampedNumberInput
                              value={vRule.quality ?? qRange.defaultValue}
                              min={qRange.min}
                              max={qRange.max}
                              step={qRange.step}
                              integer={qRange.integerOnly}
                              fallback={qRange.defaultValue}
                              onCommit={(next) =>
                                draft.video_rule.rule === "transcode_gpu" &&
                                setDraft({
                                  ...draft,
                                  video_rule: {
                                    ...draft.video_rule,
                                    quality: next,
                                  },
                                })
                              }
                            />
                          </div>
                        </div>
                      );
                    })()}
                    <div className="prop-inline" style={{ gap: 16 }}>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={draft.video_rule.preserve_dynamic_hdr ?? true}
                          onChange={(e) =>
                            draft.video_rule.rule === "transcode_gpu" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                preserve_dynamic_hdr: e.target.checked,
                              },
                            })
                          }
                        />
                        <span>{t("presetEditor.preserveDynamicHdr")}</span>
                      </label>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={draft.video_rule.auto_crop ?? true}
                          onChange={(e) =>
                            draft.video_rule.rule === "transcode_gpu" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                auto_crop: e.target.checked,
                              },
                            })
                          }
                        />
                        <span>{t("presetEditor.autoCrop")}</span>
                      </label>
                    </div>
                  </>
                )}

                {draft.video_rule.rule === "transcode_nv_enc_c" && (() => {
                  const vRule = draft.video_rule;
                  const qRange = getVideoQualityRange("nv_enc_c", vRule.codec);
                  return (
                    <div className="prop-grid-2">
                      <div className="prop-row">
                        <label className="prop-label">{t("presetEditor.gpuCodec")}</label>
                        <select
                          value={vRule.codec}
                          onChange={(e) => {
                            if (draft.video_rule.rule !== "transcode_nv_enc_c") return;
                            const nextCodec = e.target.value as TargetVideoCodec;
                            const nextRange = getVideoQualityRange("nv_enc_c", nextCodec);
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                codec: nextCodec,
                                qvbr: clampQualityToRange(
                                  draft.video_rule.qvbr ?? nextRange.defaultValue,
                                  nextRange
                                ),
                              },
                            });
                          }}
                        >
                          <option value="hevc">HEVC</option>
                          <option value="av1">AV1</option>
                          <option value="h264">H.264</option>
                        </select>
                      </div>
                      <div className="prop-row">
                        <label className="prop-label">
                          {withRangeLabel("QVBR:", qRange.min, qRange.max)}
                        </label>
                        <ClampedNumberInput
                          value={vRule.qvbr ?? qRange.defaultValue}
                          min={qRange.min}
                          max={qRange.max}
                          step={qRange.step}
                          integer={qRange.integerOnly}
                          fallback={qRange.defaultValue}
                          onCommit={(next) =>
                            draft.video_rule.rule === "transcode_nv_enc_c" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                qvbr: next,
                              },
                            })
                          }
                        />
                      </div>
                    </div>
                  );
                })()}
              </div>
            </div>

            {/* Audio Rule */}
            <div className="prop-section">
              <div className="prop-section-toggle">{t("presetEditor.audioRule")}</div>
              <div className="prop-section-body">
                <div className="prop-row">
                  <label className="prop-label">{t("presetEditor.audioAction")}</label>
                  <select
                    value={draft.audio_rule.rule}
                    onChange={(e) => {
                      const r = e.target.value as CustomAudioRule["rule"];
                      let audio_rule: CustomAudioRule;
                      switch (r) {
                        case "copy_all":
                          audio_rule = { rule: "copy_all" };
                          break;
                        case "keep_preferred_copy_only":
                          audio_rule = { rule: "keep_preferred_copy_only" };
                          break;
                        case "keep_preferred_convert_dts":
                          audio_rule = {
                            rule: "keep_preferred_convert_dts",
                            target_codec: "eac3",
                            bitrate_kbps: 1536,
                          };
                          break;
                        case "keep_preferred_convert_all":
                          audio_rule = {
                            rule: "keep_preferred_convert_all",
                            target_codec: "eac3",
                            bitrate_kbps: 1536,
                          };
                          break;
                        case "drop_all":
                          audio_rule = { rule: "drop_all" };
                          break;
                      }
                      setDraft({ ...draft, audio_rule });
                    }}
                  >
                    <option value="copy_all">{t("presetEditor.audio.copyAll")}</option>
                    <option value="keep_preferred_copy_only">
                      {t("presetEditor.audio.keepPreferredCopy")}
                    </option>
                    <option value="keep_preferred_convert_dts">
                      {t("presetEditor.audio.keepPreferredConvertDts")}
                    </option>
                    <option value="keep_preferred_convert_all">
                      {t("presetEditor.audio.keepPreferredConvertAll")}
                    </option>
                    <option value="drop_all">{t("presetEditor.audio.dropAll")}</option>
                  </select>
                </div>

                {(draft.audio_rule.rule === "keep_preferred_convert_dts" ||
                  draft.audio_rule.rule === "keep_preferred_convert_all") && (
                  <div className="prop-grid-2">
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.targetCodec")}</label>
                      <select
                        value={draft.audio_rule.target_codec}
                        onChange={(e) =>
                          (draft.audio_rule.rule === "keep_preferred_convert_dts" ||
                            draft.audio_rule.rule === "keep_preferred_convert_all") &&
                          setDraft({
                            ...draft,
                            audio_rule: {
                              ...draft.audio_rule,
                              target_codec: e.target.value as TargetAudioCodec,
                            },
                          })
                        }
                      >
                        <option value="eac3">E-AC3</option>
                        <option value="ac3">AC3</option>
                        <option value="aac">AAC</option>
                        <option value="flac">FLAC</option>
                        <option value="opus">Opus</option>
                        <option value="wav_s24le">WAV 24-bit</option>
                      </select>
                    </div>
                    <div className="prop-row">
                      <label className="prop-label">{t("prop.bitrateKbps")}</label>
                      <input
                        type="number"
                        value={draft.audio_rule.bitrate_kbps ?? ""}
                        placeholder={t("common.auto")}
                        onChange={(e) =>
                          (draft.audio_rule.rule === "keep_preferred_convert_dts" ||
                            draft.audio_rule.rule === "keep_preferred_convert_all") &&
                          setDraft({
                            ...draft,
                            audio_rule: {
                              ...draft.audio_rule,
                              bitrate_kbps:
                                e.target.value === ""
                                  ? null
                                  : Number.parseInt(e.target.value, 10) || null,
                            },
                          })
                        }
                      />
                    </div>
                  </div>
                )}
              </div>
            </div>

            {/* Subtitle Rule */}
            <div className="prop-section">
              <div className="prop-section-toggle">{t("presetEditor.subAndFinalRule")}</div>
              <div className="prop-section-body">
                <div className="prop-row">
                  <label className="prop-label">{t("presetEditor.subAction")}</label>
                  <select
                    value={draft.subtitle_rule.rule}
                    onChange={(e) => {
                      const r = e.target.value as CustomSubtitleRule["rule"];
                      let subtitle_rule: CustomSubtitleRule;
                      switch (r) {
                        case "copy_all":
                          subtitle_rule = { rule: "copy_all" };
                          break;
                        case "keep_preferred_copy_all":
                          subtitle_rule = { rule: "keep_preferred_copy_all" };
                          break;
                        case "keep_preferred_text_only":
                          subtitle_rule = { rule: "keep_preferred_text_only" };
                          break;
                        case "keep_preferred_ocr_graphical":
                          subtitle_rule = {
                            rule: "keep_preferred_ocr_graphical",
                            target_format: "srt",
                            fix_common_errors: true,
                            engine: "paddle_ocr",
                          };
                          break;
                        case "drop_all":
                          subtitle_rule = { rule: "drop_all" };
                          break;
                      }
                      setDraft({ ...draft, subtitle_rule });
                    }}
                  >
                    <option value="copy_all">{t("presetEditor.sub.copyAll")}</option>
                    <option value="keep_preferred_copy_all">
                      {t("presetEditor.sub.keepPreferredCopy")}
                    </option>
                    <option value="keep_preferred_text_only">
                      {t("presetEditor.sub.keepPreferredText")}
                    </option>
                    <option value="keep_preferred_ocr_graphical">
                      {t("presetEditor.sub.keepPreferredOcr")}
                    </option>
                    <option value="drop_all">{t("presetEditor.sub.dropAll")}</option>
                  </select>
                </div>

                {draft.subtitle_rule.rule === "keep_preferred_ocr_graphical" && (
                  <>
                    <div className="prop-row">
                      <label className="prop-label">{t("presetEditor.ocrFormat")}</label>
                      <select
                        value={draft.subtitle_rule.target_format}
                        onChange={(e) =>
                          draft.subtitle_rule.rule === "keep_preferred_ocr_graphical" &&
                          setDraft({
                            ...draft,
                            subtitle_rule: {
                              ...draft.subtitle_rule,
                              target_format: e.target.value as TargetSubtitleFormat,
                            },
                          })
                        }
                      >
                        <option value="srt">SRT</option>
                        <option value="ass">ASS</option>
                        <option value="web_vtt">WebVTT</option>
                      </select>
                    </div>
                    <div className="prop-row">
                      <label className="prop-label">{t("presetEditor.ocrEngine")}</label>
                      <select
                        value={draft.subtitle_rule.engine ?? "paddle_ocr"}
                        onChange={(e) =>
                          draft.subtitle_rule.rule === "keep_preferred_ocr_graphical" &&
                          setDraft({
                            ...draft,
                            subtitle_rule: {
                              ...draft.subtitle_rule,
                              engine: e.target.value as OcrEngineKind,
                            },
                          })
                        }
                      >
                        <option value="paddle_ocr">
                          PaddleOCR ({t("prop.ocr.tier.balanced")})
                        </option>
                        <option value="tesseract">
                          Tesseract 5 ({t("prop.ocr.tier.faster")})
                        </option>
                        <option value="vision_llm">
                          Vision-LLM ({t("prop.ocr.tier.best")})
                        </option>
                      </select>
                    </div>
                  </>
                )}

                <div className="prop-grid-2">
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={draft.keep_chapters ?? true}
                      onChange={(e) => setDraft({ ...draft, keep_chapters: e.target.checked })}
                    />
                    <span>{t("presetEditor.keepChapters")}</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={draft.keep_attachments ?? false}
                      onChange={(e) => setDraft({ ...draft, keep_attachments: e.target.checked })}
                    />
                    <span>{t("presetEditor.keepAttachments")}</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={draft.drop_commentary ?? true}
                      onChange={(e) => setDraft({ ...draft, drop_commentary: e.target.checked })}
                    />
                    <span>{t("presetEditor.dropCommentary")}</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={draft.verify_output ?? true}
                      onChange={(e) => setDraft({ ...draft, verify_output: e.target.checked })}
                    />
                    <span>{t("presetEditor.verifyMediaInfo")}</span>
                  </label>
                </div>

                {draft.is_demux && (
                  <div className="hdr-subgroup" style={{ marginTop: 6 }}>
                    <div className="hdr-subgroup-title">
                      {t("presetEditor.demuxSidecarsTitle")}
                    </div>
                    <div className="prop-grid-2">
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={Boolean(draft.demux_extract_rpu)}
                          onChange={(e) =>
                            setDraft({ ...draft, demux_extract_rpu: e.target.checked })
                          }
                        />
                        <span>{t("demux.sidecar.rpuTitle")}</span>
                      </label>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={Boolean(draft.demux_extract_bl)}
                          onChange={(e) =>
                            setDraft({ ...draft, demux_extract_bl: e.target.checked })
                          }
                        />
                        <span>{t("demux.sidecar.blTitle")}</span>
                      </label>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={Boolean(draft.demux_extract_el)}
                          onChange={(e) =>
                            setDraft({ ...draft, demux_extract_el: e.target.checked })
                          }
                        />
                        <span>{t("demux.sidecar.elTitle")}</span>
                      </label>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={Boolean(draft.demux_extract_hdr10_plus)}
                          onChange={(e) =>
                            setDraft({ ...draft, demux_extract_hdr10_plus: e.target.checked })
                          }
                        />
                        <span>{t("demux.sidecar.hdr10pTitle")}</span>
                      </label>
                    </div>
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
