import React from "react";
import { useI18n } from "../i18n";
import type {
  DaemonConnectionInfo,
  HardwareCapabilities,
  JobSummary,
} from "../types/ipc";
import {
  formatEta,
  formatJobDisplayName,
  isFfmpegNvencAvailable,
} from "../utils/format";
import type { NodeLiveMetrics } from "./QueueView";

interface StatusBarProps {
  daemonInfo: DaemonConnectionInfo | null;
  daemonError: string | null;
  hardware: HardwareCapabilities | null;
  jobs: JobSummary[];
  nodeMetrics: Record<string, NodeLiveMetrics>;
  warningCount: number;
  errorCount: number;
  onReconnect: () => void;
  onOpenQueue: () => void;
}

export const StatusBar: React.FC<StatusBarProps> = React.memo(({
  daemonInfo,
  daemonError,
  hardware,
  jobs,
  nodeMetrics,
  warningCount,
  errorCount,
  onReconnect,
  onOpenQueue,
}) => {
  const { t } = useI18n();
  const queued = jobs.filter((j) => j.status === "queued").length;
  const running = jobs.filter((j) => j.status === "running");
  const currentJob = running[0] ?? null;
  const pct =
    running.length > 0
      ? Math.max(
          0,
          Math.min(
            100,
            running.reduce((sum, j) => sum + j.progress_percent, 0) / running.length
          )
        )
      : 0;
  const etaValues = running
    .map((j) => j.eta_seconds ?? nodeMetrics[j.job_id]?.etaSeconds ?? null)
    .filter((v): v is number => v != null && Number.isFinite(v));
  const etaSec = etaValues.length > 0 ? Math.max(...etaValues) : null;

  const primaryGpu = hardware?.gpus?.[0];
  const gpuText = !hardware
    ? t("status.detectingGpu")
    : primaryGpu
      ? (() => {
          const v = primaryGpu.vendor ?? "nvidia";
          const encTag =
            v === "nvidia"
              ? hardware?.nvencc_available
                ? "NVEncC"
                : isFfmpegNvencAvailable(hardware)
                  ? "NVENC"
                  : ""
              : v === "intel"
                ? hardware?.qsvencc_available
                  ? "QSVEncC"
                  : hardware?.qsv_available
                    ? "QSV"
                    : ""
                : hardware?.vceencc_available
                  ? "VCEEncC"
                  : hardware?.amf_available
                    ? "AMF"
                    : "";
          const extra =
            hardware && hardware.gpus.length > 1
              ? ` (+${hardware.gpus.length - 1})`
              : "";
          const tag = encTag ? ` (${encTag})` : "";
          return t("status.gpuLabel", { label: `${primaryGpu.name}${tag}${extra}` });
        })()
      : hardware?.cuda_available
        ? t("status.gpuLabel", { label: t("status.cudaActive") })
        : hardware?.qsv_available
          ? t("status.gpuLabel", { label: "QSV" })
          : hardware?.amf_available
            ? t("status.gpuLabel", { label: "AMF" })
            : t("status.cpuOnly");

  const gpuTooltip =
    hardware && hardware.gpus.length > 0
      ? hardware.gpus
          .map((g) => {
            const vendor = (g.vendor ?? "nvidia").toUpperCase();
            const vram = g.vram_mb ? ` (${g.vram_mb} MB)` : "";
            return `[${vendor}] #${g.device_id} ${g.name}${vram}`;
          })
          .join("\n")
      : undefined;

  const progressTooltip =
    running.length > 0
      ? running
          .map((j) => {
            const jEta = j.eta_seconds ?? nodeMetrics[j.job_id]?.etaSeconds;
            const etaPart = jEta != null ? ` (ETA ${formatEta(jEta)})` : "";
            const label = formatJobDisplayName(j.output_path, j.job_id, j.display_name);
            return `${label}: ${j.current_node ?? `${Math.round(j.progress_percent)}%`}${etaPart}`;
          })
          .join("\n")
      : t("status.jobProgressTooltip");

  return (
    <footer className="status-bar">
      <div className="status-bar-group">
        <button
          className="status-pill"
          onClick={onReconnect}
          title={
            daemonError
              ? t("status.errorTooltip", { error: daemonError })
              : t("status.pipeTooltip")
          }
        >
          <span className={`status-dot ${daemonInfo?.connected ? "online" : "offline"}`} />
          <span>
            {daemonInfo?.connected
              ? t("status.daemonConnected", {
                  daemonVersion: daemonInfo.daemon_version,
                  protocolVersion: daemonInfo.protocol_version,
                })
              : t("status.daemonDisconnected")}
          </span>
        </button>

        <span style={{ color: "var(--text-muted)" }} title={gpuTooltip}>
          {gpuText}
        </span>
      </div>

      <div className="status-bar-group">
        <span
          style={{ cursor: "pointer" }}
          onClick={onOpenQueue}
          title={t("status.openQueueTooltip")}
        >
          {t("status.activities", { queued, running: running.length })}
        </span>
        <span>
          {t("status.issuesSummary", { warnings: warningCount, errors: errorCount })}
        </span>
        <div
          className="status-progress-wrap"
          title={currentJob ? progressTooltip : t("status.jobProgressTooltip")}
        >
          <span>{t("status.progress")}</span>
          <div className="mini-progress">
            <div className="mini-progress-fill" style={{ width: `${pct}%` }} />
          </div>
          <span className="mono" style={{ minWidth: 38, textAlign: "right" }}>
            {Math.round(pct)}%
          </span>
          {running.length > 0 && (
            <span className="mono status-eta" title={t("status.etaTooltip")}>
              • ETA {etaSec != null ? formatEta(etaSec) : "--"}
            </span>
          )}
        </div>
      </div>
    </footer>
  );
});
