import React, { useMemo, useState } from "react";
import { AlertTriangle, Copy, Loader2, X, Zap } from "lucide-react";
import { useI18n } from "../i18n";
import type { MkvHeaderPatchSpec } from "../types/ipc";
import { basename, extractErrorMessage, formatBytes } from "../utils/format";
import type { InPlacePatchEvaluation } from "../utils/inPlacePatch";

interface InPlacePatchModalProps {
  evaluation: InPlacePatchEvaluation;
  onApplyPatch: (spec: MkvHeaderPatchSpec) => Promise<void>;
  onClose: () => void;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

export const InPlacePatchModal: React.FC<InPlacePatchModalProps> = ({
  evaluation,
  onApplyPatch,
  onClose,
  onNotify,
}) => {
  const { t } = useI18n();
  const target = evaluation.targetSource;
  const origTitle = (target?.graph.title ?? "").trim();

  const [segmentTitle, setSegmentTitle] = useState(target?.graph.title ?? "");
  const [saveUndoSnapshot, setSaveUndoSnapshot] = useState(true);
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const spec = useMemo(
    () =>
      evaluation.buildSpec({
        segmentTitleDraft: segmentTitle,
        saveUndoSnapshot,
      }),
    [evaluation, segmentTitle, saveUndoSnapshot]
  );

  const liveDiffs = useMemo(() => {
    const items = [...evaluation.diffs];
    const nextSeg = segmentTitle.trim();
    if (nextSeg !== origTitle) {
      items.unshift({
        kind: "segment",
        label: t("inPlace.diffSegmentTitle"),
        detail:
          nextSeg === ""
            ? `"${origTitle}" → (${t("inPlace.deletedLabel")})`
            : `"${origTitle || "-"}" → "${nextSeg}"`,
      });
    }
    return items;
  }, [evaluation.diffs, segmentTitle, origTitle, t]);

  const cmdPreview = useMemo(
    () => (spec ? evaluation.buildCommandPreview(spec) : ""),
    [evaluation, spec]
  );

  if (!target) return null;

  const handleCopyCmd = () => {
    if (!cmdPreview) return;
    void navigator.clipboard.writeText(cmdPreview).then(
      () => onNotify("info", t("common.copiedToClipboard", { label: t("mux.commandLabel") })),
      () => onNotify("error", t("common.clipboardCopyFailed"))
    );
  };

  const handleSubmit = async () => {
    if (!spec || submitting) return;
    setErrorMsg(null);
    setSubmitting(true);
    try {
      await onApplyPatch(spec);
      onClose();
    } catch (err) {
      setErrorMsg(extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div
      className="modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) onClose();
      }}
    >
      <div className="modal-window modal-window-wide" role="dialog" aria-modal="true">
        <div className="modal-header">
          <div className="prop-inline" style={{ gap: 8 }}>
            <Zap size={15} className="icon-emerald" />
            <span>{t("inPlace.modalTitle")}</span>
          </div>
          <button
            type="button"
            className="btn btn-sm btn-icon"
            disabled={submitting}
            onClick={onClose}
            title={t("common.close")}
          >
            <X size={14} />
          </button>
        </div>

        <div className="modal-body">
          <div className="patch-target-strip">
            <div className="patch-target-main">
              <strong>{basename(target.path)}</strong>
              <span className="badge badge-emerald-static">
                {formatBytes(target.graph.file_size_bytes)}
              </span>
            </div>
            <div className="mono patch-target-path" title={target.path}>
              {target.path}
            </div>
            <div className="patch-target-note">{t("inPlace.targetNote")}</div>
          </div>

          <div className="prop-row">
            <label className="prop-label">{t("inPlace.segmentTitleLabel")}</label>
            <input
              type="text"
              value={segmentTitle}
              disabled={submitting}
              placeholder={t("inPlace.segmentTitlePlaceholder")}
              onChange={(e) => setSegmentTitle(e.target.value)}
            />
          </div>

          <div className="prop-row-stack">
            <label className="prop-label">
              {t("inPlace.pendingChangesLabel", { count: liveDiffs.length })}
            </label>
            <div className="patch-diff-list">
              {liveDiffs.length === 0 ? (
                <div className="patch-diff-empty">{t("inPlace.noChanges")}</div>
              ) : (
                liveDiffs.map((d, idx) => (
                  <div key={`${d.kind}-${d.label}-${idx}`} className="patch-diff-item">
                    <span className={`patch-diff-tag kind-${d.kind}`}>{d.label}</span>
                    <span className="patch-diff-detail">{d.detail}</span>
                  </div>
                ))
              )}
            </div>
          </div>

          <div className="prop-row-stack">
            <div className="patch-cmd-header">
              <label className="prop-label">{t("inPlace.commandPreviewLabel")}</label>
              <button
                type="button"
                className="btn btn-sm"
                disabled={!cmdPreview}
                onClick={handleCopyCmd}
              >
                <Copy size={12} />
                <span>{t("common.copy")}</span>
              </button>
            </div>
            <pre className="patch-cmd-box mono">{cmdPreview || "-"}</pre>
          </div>

          <label className="prop-inline" style={{ cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={saveUndoSnapshot}
              disabled={submitting}
              onChange={(e) => setSaveUndoSnapshot(e.target.checked)}
            />
            <span>{t("inPlace.saveUndoCheckbox")}</span>
          </label>

          {evaluation.hasDeletedAttachments && (
            <div className="alert-box warn">
              <div className="prop-inline" style={{ gap: 6 }}>
                <AlertTriangle size={14} />
                <span>{t("inPlace.deleteAttachmentWarning")}</span>
              </div>
            </div>
          )}

          {errorMsg && <div className="alert-box error">{errorMsg}</div>}

          <div className="patch-modal-footer">
            <button type="button" className="btn" disabled={submitting} onClick={onClose}>
              {t("common.cancel")}
            </button>
            <button
              type="button"
              className="btn btn-emerald"
              disabled={!spec || submitting}
              onClick={() => void handleSubmit()}
            >
              {submitting ? (
                <Loader2 size={14} className="icon-spin" />
              ) : (
                <Zap size={14} />
              )}
              <span>{t("inPlace.confirmButton")}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
