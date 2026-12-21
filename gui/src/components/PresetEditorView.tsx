import React, { useState } from "react";
import { Plus, Save, Trash2 } from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type {
  ContainerFormat,
  CustomAudioRule,
  CustomPresetSpec,
  CustomSubtitleRule,
  CustomVideoRule,
  FelBakeEncoderBackend,
  HardwareCapabilities,
  PresetInfo,
  TargetAudioCodec,
  TargetSubtitleFormat,
  TargetVideoCodec,
  VideoEncoderBackend,
} from "../types/ipc";
import { extractErrorMessage } from "../utils/format";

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
    video_rule: { rule: "convert_dv7_to81", crop_rpu: true },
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
        setDraft(spec);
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

            {/* Video Rule */}
            <div className="prop-section">
              <div className="prop-section-toggle">{t("presetEditor.videoRule")}</div>
              <div className="prop-section-body">
                <div className="prop-row">
                  <label className="prop-label">{t("presetEditor.videoAction")}</label>
                  <select
                    value={draft.video_rule.rule}
                    onChange={(e) => {
                      const r = e.target.value as CustomVideoRule["rule"];
                      let video_rule: CustomVideoRule;
                      switch (r) {
                        case "copy":
                          video_rule = { rule: "copy" };
                          break;
                        case "drop":
                          video_rule = { rule: "drop" };
                          break;
                        case "convert_dv7_to81":
                          video_rule = { rule: "convert_dv7_to81", crop_rpu: true };
                          break;
                        case "bake_dv7_fel_to81":
                          video_rule = {
                            rule: "bake_dv7_fel_to81",
                            backend: null,
                            quality: 18,
                            preset: null,
                            auto_crop: true,
                            use_vs_resizer: true,
                          };
                          break;
                        case "strip_dv_to_hdr10":
                          video_rule = { rule: "strip_dv_to_hdr10" };
                          break;
                        case "strip_hdr10_plus":
                          video_rule = { rule: "strip_hdr10_plus" };
                          break;
                        case "convert_hdr10_plus_to_dv81":
                          video_rule = { rule: "convert_hdr10_plus_to_dv81" };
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
                      }
                      setDraft({ ...draft, video_rule });
                    }}
                  >
                    <option value="copy">{t("presetEditor.video.copy")}</option>
                    <option value="convert_dv7_to81">{t("presetEditor.video.dv7To81")}</option>
                    <option value="bake_dv7_fel_to81">{t("presetEditor.video.bakeDv7Fel")}</option>
                    <option value="strip_dv_to_hdr10">{t("presetEditor.video.stripDv")}</option>
                    <option value="strip_hdr10_plus">{t("presetEditor.video.stripHdr10Plus")}</option>
                    <option value="convert_hdr10_plus_to_dv81">
                      {t("presetEditor.video.hdr10PlusToDv81")}
                    </option>
                    <option value="transcode_gpu">{t("presetEditor.video.gpu")}</option>
                    {draft.video_rule.rule === "transcode_nv_enc_c" && (
                      <option value="transcode_nv_enc_c">{t("presetEditor.video.nvencc")}</option>
                    )}
                    <option value="drop">{t("presetEditor.video.drop")}</option>
                  </select>
                </div>

                {draft.video_rule.rule === "convert_dv7_to81" && (
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={draft.video_rule.crop_rpu ?? true}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          video_rule: { rule: "convert_dv7_to81", crop_rpu: e.target.checked },
                        })
                      }
                    />
                    <span>{t("prop.applyCropL5Rpu")}</span>
                  </label>
                )}

                {draft.video_rule.rule === "bake_dv7_fel_to81" && (
                  <>
                    <div className="prop-grid-2">
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.fel.backend")}</label>
                        <select
                          value={draft.video_rule.backend ?? ""}
                          onChange={(e) =>
                            draft.video_rule.rule === "bake_dv7_fel_to81" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                backend:
                                  e.target.value === ""
                                    ? null
                                    : (e.target.value as FelBakeEncoderBackend),
                                preset: null,
                              },
                            })
                          }
                        >
                          <option value="">{t("presetEditor.gpuBackendAuto")}</option>
                          <option value="nv_enc_c">NVEncC64 (NVIDIA)</option>
                          <option value="qsv_enc_c">QSVEncC64 (Intel)</option>
                          <option value="vce_enc_c">VCEEncC64 (AMD)</option>
                          <option value="x265">libx265 (CPU)</option>
                        </select>
                      </div>
                      <div className="prop-row">
                        <label className="prop-label">{t("prop.fel.quality")}</label>
                        <input
                          type="number"
                          min={0}
                          max={51}
                          step={0.5}
                          value={draft.video_rule.quality ?? 18}
                          onChange={(e) =>
                            draft.video_rule.rule === "bake_dv7_fel_to81" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                quality: Math.max(
                                  0,
                                  Math.min(51, Number.parseFloat(e.target.value) || 18)
                                ),
                              },
                            })
                          }
                        />
                      </div>
                    </div>
                    <div className="prop-inline" style={{ gap: 16 }}>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={draft.video_rule.auto_crop ?? true}
                          onChange={(e) =>
                            draft.video_rule.rule === "bake_dv7_fel_to81" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                auto_crop: e.target.checked,
                              },
                            })
                          }
                        />
                        <span>{t("prop.crop.autoHw")}</span>
                      </label>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={draft.video_rule.use_vs_resizer ?? true}
                          onChange={(e) =>
                            draft.video_rule.rule === "bake_dv7_fel_to81" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                use_vs_resizer: e.target.checked,
                              },
                            })
                          }
                        />
                        <span>{t("prop.fel.useVsResizer")}</span>
                      </label>
                    </div>
                  </>
                )}

                {draft.video_rule.rule === "transcode_gpu" && (
                  <>
                    <div className="prop-row">
                      <label className="prop-label">{t("presetEditor.gpuBackend")}</label>
                      <select
                        value={draft.video_rule.backend ?? ""}
                        onChange={(e) =>
                          draft.video_rule.rule === "transcode_gpu" &&
                          setDraft({
                            ...draft,
                            video_rule: {
                              ...draft.video_rule,
                              backend:
                                e.target.value === ""
                                  ? null
                                  : (e.target.value as VideoEncoderBackend),
                              preset: null,
                            },
                          })
                        }
                      >
                        <option value="">{t("presetEditor.gpuBackendAuto")}</option>
                        <option value="nv_enc_c">
                          NVEncC64 (NVIDIA){hardware?.nvencc_available ? " ✓" : ""}
                        </option>
                        <option value="qsv_enc_c">
                          QSVEncC64 (Intel){hardware?.qsvencc_available ? " ✓" : ""}
                        </option>
                        <option value="vce_enc_c">
                          VCEEncC64 (AMD){hardware?.vceencc_available ? " ✓" : ""}
                        </option>
                        <option value="ffmpeg_nvenc">
                          FFmpeg NVENC (NVIDIA){hardware?.nvenc_available ? " ✓" : ""}
                        </option>
                        <option value="ffmpeg_qsv">
                          FFmpeg QSV (Intel){hardware?.qsv_available ? " ✓" : ""}
                        </option>
                        <option value="ffmpeg_amf">
                          FFmpeg AMF (AMD){hardware?.amf_available ? " ✓" : ""}
                        </option>
                      </select>
                    </div>
                    <div className="prop-grid-2">
                      <div className="prop-row">
                        <label className="prop-label">{t("presetEditor.gpuCodec")}</label>
                        <select
                          value={draft.video_rule.codec}
                          onChange={(e) =>
                            draft.video_rule.rule === "transcode_gpu" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                codec: e.target.value as TargetVideoCodec,
                              },
                            })
                          }
                        >
                          <option value="hevc">HEVC</option>
                          <option value="av1">AV1</option>
                          <option value="h264">H.264</option>
                        </select>
                      </div>
                      <div className="prop-row">
                        <label className="prop-label">{t("presetEditor.quality")}</label>
                        <input
                          type="number"
                          value={draft.video_rule.quality ?? 20}
                          onChange={(e) =>
                            draft.video_rule.rule === "transcode_gpu" &&
                            setDraft({
                              ...draft,
                              video_rule: {
                                ...draft.video_rule,
                                quality: Number.parseFloat(e.target.value) || 20,
                              },
                            })
                          }
                        />
                      </div>
                    </div>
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

                {draft.video_rule.rule === "transcode_nv_enc_c" && (
                  <div className="prop-grid-2">
                    <div className="prop-row">
                      <label className="prop-label">{t("presetEditor.gpuCodec")}</label>
                      <select
                        value={draft.video_rule.codec}
                        onChange={(e) =>
                          draft.video_rule.rule === "transcode_nv_enc_c" &&
                          setDraft({
                            ...draft,
                            video_rule: {
                              ...draft.video_rule,
                              codec: e.target.value as TargetVideoCodec,
                            },
                          })
                        }
                      >
                        <option value="hevc">HEVC</option>
                        <option value="av1">AV1</option>
                        <option value="h264">H.264</option>
                      </select>
                    </div>
                    <div className="prop-row">
                      <label className="prop-label">QVBR:</label>
                      <input
                        type="number"
                        value={draft.video_rule.qvbr ?? 20}
                        onChange={(e) =>
                          draft.video_rule.rule === "transcode_nv_enc_c" &&
                          setDraft({
                            ...draft,
                            video_rule: {
                              ...draft.video_rule,
                              qvbr: Number.parseFloat(e.target.value) || 20,
                            },
                          })
                        }
                      />
                    </div>
                  </div>
                )}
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
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
