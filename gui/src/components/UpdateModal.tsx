import React, { useEffect, useState } from "react";
import {
  AlertTriangle,
  ArrowRight,
  Download,
  ExternalLink,
  Loader2,
  ShieldCheck,
  X,
} from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type { UpdateProgressEvent, UpdateReleaseInfo } from "../types/ipc";
import { extractErrorMessage, formatBytes } from "../utils/format";

interface UpdateModalProps {
  currentVersion: string;
  release: UpdateReleaseInfo;
  hasRunningJobs: boolean;
  onClose: () => void;
  onSkipVersion: (version: string) => Promise<void>;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

export const UpdateModal: React.FC<UpdateModalProps> = ({
  currentVersion,
  release,
  hasRunningJobs,
  onClose,
  onSkipVersion,
  onNotify,
}) => {
  const { t, localeMeta } = useI18n();
  const [downloading, setDownloading] = useState(false);
  const [progress, setProgress] = useState<UpdateProgressEvent | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const isPortable = release.install_kind === "portable";
  const blockInstallForJobs = !isPortable && hasRunningJobs;

  useEffect(() => {
    if (!downloading) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    ipcApi
      .onUpdateProgress((ev) => {
        if (!cancelled) setProgress(ev);
      })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  }, [downloading]);

  const formattedDate = release.published_at
    ? (() => {
        const d = new Date(release.published_at);
        return Number.isNaN(d.getTime())
          ? release.published_at
          : d.toLocaleDateString(localeMeta.bcp47);
      })()
    : null;

  const handleInstall = async () => {
    setErrorMsg(null);
    setProgress(null);
    setDownloading(true);
    try {
      const res = await ipcApi.downloadAndInstallUpdate(release);
      if (res.launched_installer) {
        onNotify("info", t("update.launchingNotice", { version: release.version }));
      } else {
        onNotify("success", t("update.portableReadyNotice", { version: release.version }));
        try {
          await ipcApi.openPathInExplorer(res.file_path);
        } catch {
          // Non-fatal if Explorer cannot be opened automatically
        }
        onClose();
      }
    } catch (err) {
      const msg = extractErrorMessage(err, t("common.unexpectedError"));
      if (msg.toLowerCase().includes("cancelled")) {
        setErrorMsg(null);
        onNotify("info", t("update.cancelledNotice"));
      } else {
        setErrorMsg(msg);
      }
    } finally {
      setDownloading(false);
    }
  };

  const handleCancelDownload = async () => {
    try {
      await ipcApi.cancelUpdateDownload();
    } catch {
      // Ignore transient errors
    }
  };

  const handleOpenGithub = async () => {
    try {
      await ipcApi.openReleaseUrl(release.html_url);
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const stageLabel = (): string => {
    switch (progress?.stage) {
      case "fetching_checksums":
        return t("update.stage.fetchingChecksums");
      case "downloading":
        return t("update.stage.downloading");
      case "verifying":
        return t("update.stage.verifying");
      case "launching":
        return t("update.stage.launching");
      case "completed":
        return t("update.stage.completed");
      case "cancelled":
        return t("update.stage.cancelled");
      default:
        return t("update.stage.preparing");
    }
  };

  return (
    <div
      className="modal-backdrop"
      onClick={() => {
        if (!downloading) onClose();
      }}
    >
      <div
        className="modal-window"
        style={{ width: 620 }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <span>{t("update.modalTitle")}</span>
          <button
            type="button"
            className="btn btn-sm btn-icon"
            disabled={downloading}
            onClick={onClose}
            title={t("common.close")}
          >
            <X size={14} />
          </button>
        </div>

        <div className="modal-body">
          <div className="update-version-strip">
            <div className="prop-inline" style={{ gap: 8 }}>
              <span className="mono" style={{ color: "var(--text-secondary)" }}>
                v{currentVersion}
              </span>
              <ArrowRight size={14} color="var(--accent-blue)" />
              <strong className="mono" style={{ fontSize: 14, color: "var(--accent-blue)" }}>
                v{release.version}
              </strong>
              {formattedDate && (
                <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                  • {formattedDate}
                </span>
              )}
            </div>
            <div className="badge-row">
              <span className="badge badge-hdr">
                <ShieldCheck size={11} style={{ marginRight: 3 }} />
                HTTPS TLS 1.2+
              </span>
              {release.can_auto_install && (
                <span className="badge badge-atmos">SHA-256</span>
              )}
              {isPortable && <span className="badge badge-info">Portable</span>}
            </div>
          </div>

          {release.asset_name && (
            <div style={{ fontSize: 11.5, color: "var(--text-secondary)" }}>
              <span className="mono">{release.asset_name}</span>
              {release.asset_size != null && release.asset_size > 0 && (
                <span> ({formatBytes(release.asset_size)})</span>
              )}
            </div>
          )}

          {blockInstallForJobs && (
            <div className="alert-box warn prop-inline" style={{ gap: 8 }}>
              <AlertTriangle size={14} style={{ flexShrink: 0 }} />
              <span>{t("update.runningJobsWarning")}</span>
            </div>
          )}

          {!release.can_auto_install && (
            <div className="alert-box warn prop-inline" style={{ gap: 8 }}>
              <AlertTriangle size={14} style={{ flexShrink: 0 }} />
              <span>{t("update.missingChecksumsWarning")}</span>
            </div>
          )}

          {release.body.trim().length > 0 && (
            <div>
              <div className="prop-label" style={{ marginBottom: 4 }}>
                {t("update.releaseNotesLabel")}
              </div>
              <pre className="update-notes-box">{release.body.trim()}</pre>
            </div>
          )}

          {downloading && (
            <div className="analysis-progress-card">
              <div className="analysis-progress-top">
                <div className="analysis-progress-title">
                  <Loader2 size={14} className="icon-spin" />
                  <span>{stageLabel()}</span>
                </div>
                <div className="analysis-progress-stats mono">
                  {progress?.percent != null && (
                    <strong>{progress.percent.toFixed(1)}%</strong>
                  )}
                  {progress?.downloaded_bytes != null && progress.downloaded_bytes > 0 && (
                    <span>
                      {formatBytes(progress.downloaded_bytes)}
                      {progress.total_bytes != null
                        ? ` / ${formatBytes(progress.total_bytes)}`
                        : ""}
                    </span>
                  )}
                  {progress?.speed_mb_s != null && progress.speed_mb_s > 0 && (
                    <span>{progress.speed_mb_s.toFixed(1)} MiB/s</span>
                  )}
                </div>
              </div>
              <div className="analysis-progress-track">
                {progress?.percent != null ? (
                  <div
                    className="analysis-progress-fill"
                    style={{
                      width: `${Math.min(100, Math.max(0, progress.percent))}%`,
                    }}
                  />
                ) : (
                  <div className="analysis-progress-fill indeterminate" />
                )}
              </div>
            </div>
          )}

          {errorMsg && <div className="alert-box error">{errorMsg}</div>}

          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
              flexWrap: "wrap",
              marginTop: 4,
            }}
          >
            <div className="prop-inline" style={{ gap: 6 }}>
              <button
                type="button"
                className="btn"
                disabled={downloading}
                onClick={() => void handleOpenGithub()}
              >
                <ExternalLink size={13} />
                <span>{t("update.viewOnGithub")}</span>
              </button>
              <button
                type="button"
                className="btn"
                disabled={downloading}
                onClick={() => void onSkipVersion(release.version)}
              >
                <span>{t("update.skipVersion")}</span>
              </button>
            </div>

            <div className="prop-inline" style={{ gap: 6 }}>
              {downloading ? (
                <button
                  type="button"
                  className="btn btn-danger"
                  onClick={() => void handleCancelDownload()}
                >
                  <span>{t("common.cancel")}</span>
                </button>
              ) : (
                <button type="button" className="btn" onClick={onClose}>
                  <span>{t("update.later")}</span>
                </button>
              )}
              <button
                type="button"
                className="btn btn-primary"
                disabled={downloading || !release.can_auto_install || blockInstallForJobs}
                onClick={() => void handleInstall()}
              >
                {downloading ? (
                  <Loader2 size={14} className="icon-spin" />
                ) : (
                  <Download size={14} />
                )}
                <span>
                  {isPortable ? t("update.downloadPortable") : t("update.downloadAndInstall")}
                </span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
