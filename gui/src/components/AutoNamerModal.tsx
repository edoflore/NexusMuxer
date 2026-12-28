import React, { useMemo, useRef, useState } from "react";
import { Save, Sparkles, X } from "lucide-react";
import { useI18n, type TranslationKey } from "../i18n";
import type { TrackAutoNamerConfig, TrackRowState } from "../types/ipc";
import {
  AUTO_NAMER_PRESETS,
  AUTO_NAMER_TOKENS,
  formatTrackNameFromTemplate,
  normalizeAutoNamerConfig,
} from "../utils/autoNamer";

type ActiveTemplateField = "audio_template" | "subtitle_template" | "video_template";

interface AutoNamerModalProps {
  initialConfig: Required<TrackAutoNamerConfig>;
  tracks: TrackRowState[];
  onApplyToTab: (config: Required<TrackAutoNamerConfig>) => void;
  onSaveDefault: (config: Required<TrackAutoNamerConfig>) => Promise<void>;
  onClose: () => void;
}

export const AutoNamerModal: React.FC<AutoNamerModalProps> = ({
  initialConfig,
  tracks,
  onApplyToTab,
  onSaveDefault,
  onClose,
}) => {
  const { t, formatTrackKind } = useI18n();
  const [draft, setDraft] = useState<Required<TrackAutoNamerConfig>>(() =>
    normalizeAutoNamerConfig(initialConfig)
  );
  const [savingDefault, setSavingDefault] = useState(false);
  const [activeField, setActiveField] = useState<ActiveTemplateField>("audio_template");
  const cursorRef = useRef<{ start: number; end: number }>({ start: 0, end: 0 });
  const inputRefs = useRef<Record<ActiveTemplateField, HTMLInputElement | null>>({
    audio_template: null,
    subtitle_template: null,
    video_template: null,
  });

  const handlePresetChange = (presetId: string) => {
    const found = AUTO_NAMER_PRESETS.find((p) => p.id === presetId);
    if (!found) {
      setDraft((prev) => ({ ...prev, preset_style: presetId }));
      return;
    }
    setDraft((prev) => ({
      ...prev,
      preset_style: found.id,
      audio_template: found.audio_template,
      subtitle_template: found.subtitle_template,
      video_template: found.video_template,
    }));
  };

  const handleTemplateChange = (field: ActiveTemplateField, value: string) => {
    setDraft((prev) => ({
      ...prev,
      preset_style: "custom",
      [field]: value,
    }));
  };

  const insertToken = (token: string) => {
    const el = inputRefs.current[activeField];
    const currentVal = draft[activeField];
    const start = el?.selectionStart ?? cursorRef.current.start ?? currentVal.length;
    const end = el?.selectionEnd ?? cursorRef.current.end ?? currentVal.length;
    const nextVal = currentVal.slice(0, start) + token + currentVal.slice(end);
    handleTemplateChange(activeField, nextVal);
    const nextPos = start + token.length;
    cursorRef.current = { start: nextPos, end: nextPos };
    window.requestAnimationFrame(() => {
      const target = inputRefs.current[activeField];
      if (target) {
        target.focus();
        target.setSelectionRange(nextPos, nextPos);
      }
    });
  };

  const previewRows = useMemo(() => {
    return tracks
      .filter(
        (r) =>
          r.operation.action.op !== "drop" &&
          (r.track.kind === "video" ||
            r.track.kind === "audio" ||
            r.track.kind === "subtitle")
      )
      .map((r) => {
        const currentName = (r.operation.override_title ?? r.track.title ?? "").trim();
        const nextName = formatTrackNameFromTemplate(r.track, r.operation, draft);
        return {
          uid: r.uid,
          kindLabel: formatTrackKind(r.track.kind),
          index: r.track.index,
          sourceIndex: r.sourceInputIndex,
          lang: r.operation.override_language ?? r.track.language ?? "und",
          currentName,
          nextName,
          changed: nextName != null && nextName !== currentName,
        };
      });
  }, [tracks, draft, formatTrackKind]);

  const handleSaveDefaultClick = async () => {
    if (savingDefault) return;
    setSavingDefault(true);
    try {
      await onSaveDefault(draft);
    } finally {
      setSavingDefault(false);
    }
  };

  const trackFieldCursor = (field: ActiveTemplateField, el: HTMLInputElement) => {
    setActiveField(field);
    cursorRef.current = {
      start: el.selectionStart ?? el.value.length,
      end: el.selectionEnd ?? el.value.length,
    };
  };

  return (
    <div
      className="modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="modal-window modal-window-wide" role="dialog" aria-modal="true">
        <div className="modal-header">
          <div className="prop-inline" style={{ gap: 8 }}>
            <Sparkles size={15} />
            <span>{t("autoNamer.modalTitle")}</span>
          </div>
          <button
            type="button"
            className="btn btn-sm btn-icon"
            onClick={onClose}
            title={t("common.close")}
          >
            <X size={14} />
          </button>
        </div>

        <div className="modal-body">
          <div className="prop-row">
            <label className="prop-label">{t("autoNamer.presetStyle")}</label>
            <select
              value={draft.preset_style}
              onChange={(e) => handlePresetChange(e.target.value)}
            >
              {AUTO_NAMER_PRESETS.map((p) => (
                <option key={p.id} value={p.id}>
                  {t(p.labelKey as TranslationKey)}
                </option>
              ))}
              {draft.preset_style === "custom" && (
                <option value="custom">{t("autoNamer.preset.custom")}</option>
              )}
            </select>
          </div>

          <div className="autoname-templates-grid">
            {(
              [
                ["audio_template", "autoNamer.audioTemplate"],
                ["subtitle_template", "autoNamer.subtitleTemplate"],
                ["video_template", "autoNamer.videoTemplate"],
              ] as Array<[ActiveTemplateField, TranslationKey]>
            ).map(([field, labelKey]) => (
              <div key={field} className="prop-row">
                <label className="prop-label">
                  {t(labelKey)}
                  {activeField === field && (
                    <span className="autoname-active-dot"> •</span>
                  )}
                </label>
                <input
                  ref={(el) => {
                    inputRefs.current[field] = el;
                  }}
                  type="text"
                  className="mono"
                  value={draft[field]}
                  onFocus={(e) => trackFieldCursor(field, e.currentTarget)}
                  onClick={(e) => trackFieldCursor(field, e.currentTarget)}
                  onKeyUp={(e) => trackFieldCursor(field, e.currentTarget)}
                  onChange={(e) => {
                    trackFieldCursor(field, e.currentTarget);
                    handleTemplateChange(field, e.currentTarget.value);
                  }}
                />
              </div>
            ))}
          </div>

          <div className="prop-row-stack">
            <label className="prop-label">{t("autoNamer.tokensLabel")}</label>
            <div className="token-chip-row">
              {AUTO_NAMER_TOKENS.map((tok) => (
                <button
                  key={tok}
                  type="button"
                  className="token-chip mono"
                  onClick={() => insertToken(tok)}
                  title={t("autoNamer.insertTokenTooltip", { token: tok })}
                >
                  {tok}
                </button>
              ))}
            </div>
          </div>

          <div className="prop-inline" style={{ flexWrap: "wrap", gap: 14 }}>
            <label className="prop-inline" style={{ cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={draft.apply_audio}
                onChange={(e) =>
                  setDraft((prev) => ({ ...prev, apply_audio: e.target.checked }))
                }
              />
              <span>{t("autoNamer.scopeAudio")}</span>
            </label>
            <label className="prop-inline" style={{ cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={draft.apply_subtitles}
                onChange={(e) =>
                  setDraft((prev) => ({ ...prev, apply_subtitles: e.target.checked }))
                }
              />
              <span>{t("autoNamer.scopeSubtitles")}</span>
            </label>
            <label className="prop-inline" style={{ cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={draft.apply_video}
                onChange={(e) =>
                  setDraft((prev) => ({ ...prev, apply_video: e.target.checked }))
                }
              />
              <span>{t("autoNamer.scopeVideo")}</span>
            </label>
            <label className="prop-inline" style={{ cursor: "pointer" }}>
              <input
                type="checkbox"
                checked={draft.only_unnamed}
                onChange={(e) =>
                  setDraft((prev) => ({ ...prev, only_unnamed: e.target.checked }))
                }
              />
              <span>{t("autoNamer.onlyUnnamed")}</span>
            </label>
          </div>

          <div className="prop-row-stack">
            <label className="prop-label">{t("autoNamer.previewLabel")}</label>
            <div className="autoname-preview-scroll">
              {previewRows.length === 0 ? (
                <div className="patch-diff-empty">{t("autoNamer.noTracksPreview")}</div>
              ) : (
                <table className="data-table autoname-preview-table">
                  <thead>
                    <tr>
                      <th>{t("autoNamer.colTrack")}</th>
                      <th>{t("autoNamer.colCurrent")}</th>
                      <th>{t("autoNamer.colNext")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {previewRows.map((row) => (
                      <tr key={row.uid}>
                        <td className="mono">
                          #{row.sourceIndex}:{row.index} · {row.kindLabel} ({row.lang})
                        </td>
                        <td className="autoname-prev-old">{row.currentName || "-"}</td>
                        <td className={row.changed ? "autoname-prev-new" : "autoname-prev-old"}>
                          {row.nextName ?? t("autoNamer.skipped")}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </div>
          </div>

          <div className="patch-modal-footer" style={{ justifyContent: "space-between" }}>
            <button
              type="button"
              className="btn"
              disabled={savingDefault}
              onClick={() => void handleSaveDefaultClick()}
            >
              <Save size={13} />
              <span>{t("autoNamer.saveAsDefault")}</span>
            </button>
            <div className="prop-inline" style={{ gap: 6 }}>
              <button type="button" className="btn" onClick={onClose}>
                {t("common.cancel")}
              </button>
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => {
                  onApplyToTab(draft);
                  onClose();
                }}
              >
                <Sparkles size={13} />
                <span>{t("autoNamer.applyToTab")}</span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
