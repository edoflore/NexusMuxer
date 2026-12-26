import React, { useEffect, useMemo, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Copy,
  Eye,
  EyeOff,
  Filter,
  FolderOpen,
  Play,
  RefreshCw,
  Square,
  Trash2,
} from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type { JobSummary, LogLevel, NodeTelemetry } from "../types/ipc";
import {
  extractErrorMessage,
  formatBitrateKbps,
  formatBytes,
  formatDurationMs,
  formatElapsedMs,
  formatEta,
  formatFinishClockTime,
  formatFps,
  formatJobDisplayName,
  formatSpeed,
  isExplorerPathUnreachable,
} from "../utils/format";
import type { ContextMenuEntry } from "./ContextMenu";

export interface LiveLogEntry {
  id: string;
  jobId: string;
  nodeId?: string | null;
  level: LogLevel;
  message: string;
  time: string;
}

export interface NodeLiveMetrics {
  nodeId: string;
  label?: string;
  nodePercent?: number | null;
  throughputMbS?: number | null;
  etaSeconds?: number | null;
  telemetry?: NodeTelemetry | null;
  fpsHistory?: number[];
  throughputHistory?: number[];
}

const SparklineChart: React.FC<{
  values: number[];
  color: string;
  label: string;
  currentText: string;
  avgText: string;
}> = ({ values, color, label, currentText, avgText }) => {
  if (values.length < 2) return null;
  const width = 260;
  const height = 42;
  const padY = 4;
  const minVal = Math.min(...values);
  const maxVal = Math.max(...values);
  const span = Math.max(maxVal - minVal, maxVal * 0.15, 0.5);
  const yMin = Math.max(0, minVal - span * 0.15);
  const yMax = maxVal + span * 0.15;
  const yRange = Math.max(yMax - yMin, 0.5);

  const pts = values.map((v, i) => {
    const x = (i / (values.length - 1)) * width;
    const y = height - padY - ((v - yMin) / yRange) * (height - padY * 2);
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });
  const polyPoints = pts.join(" ");
  const areaPoints = `0,${height} ${polyPoints} ${width},${height}`;

  return (
    <div className="queue-sparkline-card">
      <div className="queue-sparkline-header">
        <span>{label}</span>
        <span className="mono">
          {currentText} • {avgText}
        </span>
      </div>
      <svg
        viewBox={`0 0 ${width} ${height}`}
        preserveAspectRatio="none"
        className="queue-sparkline-svg"
        aria-label={label}
      >
        <polygon points={areaPoints} fill={color} fillOpacity={0.14} />
        <polyline
          points={polyPoints}
          fill="none"
          stroke={color}
          strokeWidth={1.75}
          strokeLinejoin="round"
          strokeLinecap="round"
        />
      </svg>
    </div>
  );
};

interface QueueViewProps {
  jobs: JobSummary[];
  logs: LiveLogEntry[];
  nodeMetrics: Record<string, NodeLiveMetrics>;
  onRefresh: () => Promise<void>;
  onClearLogs: () => void;
  onOpenContextMenu: (x: number, y: number, items: ContextMenuEntry[]) => void;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

const SHOW_LOGS_STORAGE_KEY = "nexusmuxer.queue.showLogs";

let measureCanvasCtx: CanvasRenderingContext2D | null | undefined;

function measureUiTextPx(text: string, bold = false): number {
  if (measureCanvasCtx === undefined) {
    measureCanvasCtx =
      typeof document !== "undefined"
        ? document.createElement("canvas").getContext("2d")
        : null;
  }
  if (!measureCanvasCtx) {
    return Math.ceil(text.length * (bold ? 7.2 : 6.6));
  }
  measureCanvasCtx.font = `${bold ? 600 : 400} ${bold ? 12 : 11.5}px 'Segoe UI', system-ui, sans-serif`;
  return Math.ceil(measureCanvasCtx.measureText(text).width);
}

function readShowLogsPref(): boolean {
  try {
    const raw = localStorage.getItem(SHOW_LOGS_STORAGE_KEY);
    return raw === null ? true : raw === "true";
  } catch {
    return true;
  }
}

export const QueueView: React.FC<QueueViewProps> = ({
  jobs,
  logs,
  nodeMetrics,
  onRefresh,
  onClearLogs,
  onOpenContextMenu,
  onNotify,
}) => {
  const { t } = useI18n();
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null);
  const [expandedJobIds, setExpandedJobIds] = useState<Set<string>>(() => new Set());
  const [levelFilter, setLevelFilter] = useState<"all" | LogLevel>("all");
  const [showLogs, setShowLogs] = useState<boolean>(() => readShowLogsPref());
  const [cleaningQueue, setCleaningQueue] = useState(false);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  const hasRunningJobs = jobs.some((j) => j.status === "running");
  const cancelLabel = t("common.cancel");
  const actionsHeaderLabel = t("queue.col.actions");
  const actionsColWidth = useMemo(() => {
    const iconBtnW = 30;
    const cancelBtnW = 37 + measureUiTextPx(cancelLabel, false);
    const gapW = 5;
    const cellPadX = 16;
    let maxRowButtonsW = 0;

    for (const job of jobs) {
      let rowW = 0;
      let count = 0;
      if (job.status === "queued") {
        rowW += iconBtnW;
        count += 1;
      }
      if (job.status === "queued" || job.status === "running") {
        rowW += cancelBtnW;
        count += 1;
      }
      if (job.output_path) {
        rowW += iconBtnW;
        count += 1;
      }
      if (count > 1) {
        rowW += gapW * (count - 1);
      }
      if (rowW > maxRowButtonsW) {
        maxRowButtonsW = rowW;
      }
    }

    const headerMinW = measureUiTextPx(actionsHeaderLabel, true) + cellPadX + 4;
    return Math.max(headerMinW, maxRowButtonsW + cellPadX, 54);
  }, [jobs, cancelLabel, actionsHeaderLabel]);

  useEffect(() => {
    if (!hasRunningJobs) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(timer);
  }, [hasRunningJobs]);

  const formatJobDuration = (job: JobSummary): string => {
    if (job.status === "queued") return "-";
    if (job.status === "running") {
      const start = job.started_at_unix_ms ?? job.created_at_unix_ms;
      if (!start || start <= 0) return "-";
      return formatElapsedMs(Math.max(0, nowMs - start), true);
    }
    if (job.elapsed_ms != null) {
      return formatElapsedMs(job.elapsed_ms, false);
    }
    if (job.finished_at_unix_ms != null) {
      const start =
        job.started_at_unix_ms ?? (job.status !== "cancelled" ? job.created_at_unix_ms : null);
      if (start != null && start > 0 && job.finished_at_unix_ms >= start) {
        return formatElapsedMs(job.finished_at_unix_ms - start, false);
      }
    }
    return "-";
  };

  const hasFinishedJobs = jobs.some(
    (j) => j.status === "succeeded" || j.status === "failed" || j.status === "cancelled"
  );

  const toggleLogs = () => {
    setShowLogs((prev) => {
      const next = !prev;
      try {
        localStorage.setItem(SHOW_LOGS_STORAGE_KEY, String(next));
      } catch {
        // Ignore storage errors
      }
      return next;
    });
  };

  const handleCleanQueue = async () => {
    setCleaningQueue(true);
    try {
      const res = await ipcApi.clearFinishedJobs();
      if (selectedJobId) {
        const selected = jobs.find((j) => j.job_id === selectedJobId);
        if (selected && selected.status !== "queued" && selected.status !== "running") {
          setSelectedJobId(null);
        }
      }
      setExpandedJobIds((prev) => {
        if (prev.size === 0) return prev;
        const activeIds = new Set(
          jobs
            .filter((j) => j.status === "queued" || j.status === "running")
            .map((j) => j.job_id)
        );
        const next = new Set<string>();
        prev.forEach((id) => {
          if (activeIds.has(id)) next.add(id);
        });
        return next;
      });
      await onRefresh();
      if (res.removed_count > 0) {
        onNotify("success", t("queue.cleanedSuccess", { count: res.removed_count }));
      } else {
        onNotify("info", t("queue.nothingToClean"));
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setCleaningQueue(false);
    }
  };

  const handleForceStart = async (job: JobSummary) => {
    try {
      const res = await ipcApi.forceStartJob(job.job_id);
      if (res.started) {
        const label = formatJobDisplayName(job.output_path, job.job_id, job.display_name);
        onNotify("success", t("queue.forceStartRequested", { jobId: label }));
      }
      await onRefresh();
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const handleCancel = async (job: JobSummary) => {
    try {
      await ipcApi.cancelJob(job.job_id);
      const label = formatJobDisplayName(job.output_path, job.job_id, job.display_name);
      onNotify("info", t("queue.cancelRequested", { jobId: label }));
      await onRefresh();
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const handleOpenExplorer = async (path: string) => {
    try {
      await ipcApi.openPathInExplorer(path);
    } catch (err) {
      if (isExplorerPathUnreachable(err)) {
        onNotify("error", t("queue.outputFolderUnreachable"));
      } else {
        onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
      }
    }
  };

  const copyText = (text: string, label: string) => {
    void navigator.clipboard
      .writeText(text)
      .then(() => onNotify("info", t("common.copiedToClipboard", { label })))
      .catch(() => onNotify("error", t("common.clipboardCopyFailed")));
  };

  const openJobRowContextMenu = (e: React.MouseEvent, job: JobSummary) => {
    e.preventDefault();
    e.stopPropagation();
    setSelectedJobId(job.job_id);
    const selectedText = window.getSelection()?.toString() ?? "";
    const isRunning = job.status === "queued" || job.status === "running";

    const items: ContextMenuEntry[] = [
      ...(job.status === "queued"
        ? [
            {
              id: "force-start-job",
              label: t("queue.ctx.forceStart"),
              icon: <Play size={14} />,
              onSelect: () => void handleForceStart(job),
            } satisfies ContextMenuEntry,
            { type: "separator", id: "sep-job-force" } satisfies ContextMenuEntry,
          ]
        : []),
      {
        id: "open-explorer",
        label: t("queue.ctx.showOutputInExplorer"),
        icon: <FolderOpen size={14} />,
        disabled: !job.output_path,
        onSelect: () => {
          if (job.output_path) void handleOpenExplorer(job.output_path);
        },
      },
      {
        id: "copy-output-path",
        label: t("queue.ctx.copyOutputPath"),
        icon: <Copy size={14} />,
        disabled: !job.output_path,
        onSelect: () => {
          if (job.output_path) copyText(job.output_path, t("queue.ctx.outputPathLabel"));
        },
      },
      ...(job.error
        ? [
            {
              id: "copy-job-error",
              label: t("queue.ctx.copyErrorMsg"),
              icon: <Copy size={14} />,
              onSelect: () => copyText(job.error!, t("queue.ctx.errorMsgLabel")),
            } satisfies ContextMenuEntry,
          ]
        : []),
      {
        id: "copy-job-id",
        label: t("queue.ctx.copyJobId"),
        icon: <Copy size={14} />,
        onSelect: () => copyText(job.job_id, t("queue.col.jobId")),
      },
      {
        id: "filter-logs",
        label:
          selectedJobId === job.job_id
            ? t("queue.ctx.showAllLogs")
            : t("queue.ctx.filterJobLogs"),
        icon: <Filter size={14} />,
        onSelect: () => setSelectedJobId(selectedJobId === job.job_id ? null : job.job_id),
      },
      { type: "separator", id: "sep-job-1" },
      {
        id: "cancel-job",
        label: t("queue.ctx.cancelJob"),
        icon: <Square size={14} />,
        danger: true,
        disabled: !isRunning,
        onSelect: () => void handleCancel(job),
      },
    ];

    if (selectedText.trim()) {
      items.push(
        { type: "separator", id: "sep-job-sel" },
        {
          id: "copy-sel",
          label: t("common.copySelectedText"),
          icon: <Copy size={14} />,
          shortcut: "Ctrl+C",
          onSelect: () => {
            void navigator.clipboard
              .writeText(selectedText)
              .then(() => onNotify("info", t("common.selectedTextCopied")))
              .catch(() => onNotify("error", t("common.clipboardCopyFailed")));
          },
        }
      );
    }

    onOpenContextMenu(e.clientX, e.clientY, items);
  };

  const openLogsContextMenu = (e: React.MouseEvent, lineText?: string) => {
    e.preventDefault();
    e.stopPropagation();
    const selectedText = window.getSelection()?.toString() ?? "";

    const items: ContextMenuEntry[] = [];
    if (selectedText.trim()) {
      items.push({
        id: "copy-sel-log",
        label: t("common.copySelectedText"),
        icon: <Copy size={14} />,
        shortcut: "Ctrl+C",
        onSelect: () => {
          void navigator.clipboard
            .writeText(selectedText)
            .then(() => onNotify("info", t("common.selectedTextCopied")))
            .catch(() => onNotify("error", t("common.clipboardCopyFailed")));
        },
      });
    }
    if (lineText) {
      items.push({
        id: "copy-log-line",
        label: t("queue.ctx.copyLogLine"),
        icon: <Copy size={14} />,
        onSelect: () => copyText(lineText, t("queue.ctx.logLineLabel")),
      });
    }
    items.push(
      {
        id: "copy-all-logs",
        label: t("queue.ctx.copyAllLogs"),
        icon: <Copy size={14} />,
        disabled: filteredLogs.length === 0,
        onSelect: () => {
          const dump = filteredLogs
            .map((l) => `[${l.time}] [${l.jobId}] ${l.nodeId ? `[${l.nodeId}] ` : ""}${l.message}`)
            .join("\n");
          copyText(dump, t("queue.ctx.visibleLogsLabel"));
        },
      },
      { type: "separator", id: "sep-logs" },
      {
        id: "clear-logs",
        label: t("queue.ctx.clearLogs"),
        icon: <Trash2 size={14} />,
        disabled: logs.length === 0,
        onSelect: onClearLogs,
      }
    );

    onOpenContextMenu(e.clientX, e.clientY, items);
  };

  const selectedJob = selectedJobId
    ? jobs.find((j) => j.job_id === selectedJobId) ?? null
    : null;
  const selectedJobFilterLabel = selectedJobId
    ? selectedJob?.output_path || selectedJob?.display_name
      ? `${formatJobDisplayName(selectedJob?.output_path, selectedJobId, selectedJob?.display_name)} (${selectedJobId})`
      : selectedJobId
    : null;

  const filteredLogs = logs.filter((entry) => {
    if (selectedJobId && entry.jobId !== selectedJobId) return false;
    if (levelFilter !== "all" && entry.level !== levelFilter) return false;
    return true;
  });

  const statusBadge = (status: JobSummary["status"]) => {
    switch (status) {
      case "running":
        return <span className="badge badge-atmos">{t("queue.status.running")}</span>;
      case "queued":
        return <span className="badge badge-info">{t("queue.status.queued")}</span>;
      case "succeeded":
        return <span className="badge badge-hdr">{t("queue.status.succeeded")}</span>;
      case "failed":
        return <span className="badge badge-err">{t("queue.status.failed")}</span>;
      case "cancelled":
        return <span className="badge badge-warn">{t("queue.status.cancelled")}</span>;
    }
  };

  return (
    <div className="view-page">
      <div className="view-toolbar">
        <strong>{t("queue.title", { count: jobs.length })}</strong>
        <div className="panel-header-actions">
          <button
            className="btn btn-sm"
            onClick={toggleLogs}
            title={showLogs ? t("queue.hideLogsTooltip") : t("queue.showLogsTooltip")}
          >
            {showLogs ? <EyeOff size={13} /> : <Eye size={13} />}
            <span>{showLogs ? t("queue.hideLogs") : t("queue.showLogs")}</span>
          </button>
          <button className="btn btn-sm" onClick={() => void onRefresh()}>
            <RefreshCw size={13} />
            <span>{t("queue.refresh")}</span>
          </button>
          <button
            className="btn btn-sm"
            disabled={!hasFinishedJobs || cleaningQueue}
            onClick={() => void handleCleanQueue()}
            title={t("queue.cleanQueueTooltip")}
          >
            <Trash2 size={13} />
            <span>{t("queue.cleanQueue")}</span>
          </button>
        </div>
      </div>

      <div className="panel-box" style={{ flex: showLogs ? "1 1 55%" : "1 1 100%" }}>
        <div className="table-scroll queue-table-scroll">
          {jobs.length === 0 ? (
            <div className="empty-drop-hint">{t("queue.emptyHint")}</div>
          ) : (
            <table className="data-table queue-table">
              <colgroup>
                <col style={{ width: "28%" }} />
                <col style={{ width: 98 }} />
                <col style={{ width: 156 }} />
                <col style={{ width: 80 }} />
                <col />
                <col style={{ width: actionsColWidth }} />
              </colgroup>
              <thead>
                <tr>
                  <th>{t("queue.col.output")}</th>
                  <th>{t("queue.col.status")}</th>
                  <th>{t("queue.col.progress")}</th>
                  <th>{t("queue.col.duration")}</th>
                  <th>{t("queue.col.activeNode")}</th>
                  <th className="queue-col-actions">{t("queue.col.actions")}</th>
                </tr>
              </thead>
              <tbody>
                {jobs.map((job) => {
                  const metrics = nodeMetrics[job.job_id];
                  const pct = Math.max(0, Math.min(100, job.progress_percent));
                  const displayName = formatJobDisplayName(
                    job.output_path,
                    job.job_id,
                    job.display_name
                  );
                  const isExpanded = expandedJobIds.has(job.job_id);
                  const nodeLabel = job.current_node ?? metrics?.label ?? "-";
                  const tp = job.throughput_mb_s ?? metrics?.throughputMbS;
                  const eta = job.eta_seconds ?? metrics?.etaSeconds;
                  const tel = job.telemetry ?? metrics?.telemetry ?? null;
                  const nodePct = Math.max(
                    0,
                    Math.min(100, job.active_node_percent ?? metrics?.nodePercent ?? pct)
                  );
                  const runningStats =
                    job.status === "running"
                      ? [
                          tel?.fps != null ? formatFps(tel.fps) : null,
                          tel?.speed != null ? formatSpeed(tel.speed) : null,
                          tp != null ? `${tp.toFixed(1)} MB/s` : null,
                          eta != null ? `ETA ${formatEta(eta)}` : null,
                        ]
                          .filter(Boolean)
                          .join(" • ")
                      : "";
                  const singleLineError = job.error
                    ? job.error.replace(/\s+/g, " ").trim()
                    : null;
                  const hasExpandableContent = Boolean(
                    job.status === "running" ||
                      job.error ||
                      nodeLabel.length > 42 ||
                      runningStats ||
                      tel
                  );
                  const rowTooltip = job.output_path
                    ? `${job.output_path}\n${t("queue.col.jobId")}: ${job.job_id}`
                    : `${t("queue.col.jobId")}: ${job.job_id}`;
                  const finishClock =
                    job.status === "running" && eta != null ? formatFinishClockTime(eta) : "";
                  const fpsHistory = metrics?.fpsHistory ?? [];
                  const throughputHistory = metrics?.throughputHistory ?? [];
                  const avgFps =
                    fpsHistory.length >= 2
                      ? fpsHistory.reduce((a, b) => a + b, 0) / fpsHistory.length
                      : null;
                  const avgTp =
                    throughputHistory.length >= 2
                      ? throughputHistory.reduce((a, b) => a + b, 0) / throughputHistory.length
                      : null;
                  const currentStepNum =
                    job.total_nodes > 0
                      ? Math.min(job.total_nodes, job.completed_nodes + (job.status === "running" ? 1 : 0))
                      : 0;
                  const barColor =
                    job.status === "failed"
                      ? "var(--accent-red)"
                      : job.status === "succeeded"
                        ? "var(--accent-green)"
                        : job.status === "cancelled"
                          ? "var(--accent-amber)"
                          : "var(--accent-blue)";

                  return (
                    <React.Fragment key={job.job_id}>
                      <tr
                        className={`queue-row ${selectedJobId === job.job_id ? "selected" : ""} ${
                          isExpanded ? "expanded" : ""
                        }`}
                        title={rowTooltip}
                        onClick={() => {
                          if (window.getSelection()?.toString()) return;
                          setSelectedJobId(selectedJobId === job.job_id ? null : job.job_id);
                          setExpandedJobIds((prev) => {
                            const next = new Set(prev);
                            if (next.has(job.job_id)) next.delete(job.job_id);
                            else next.add(job.job_id);
                            return next;
                          });
                        }}
                        onContextMenu={(e) => openJobRowContextMenu(e, job)}
                      >
                        <td className="mono queue-col-output">{displayName}</td>
                        <td>{statusBadge(job.status)}</td>
                        <td>
                          <div className="prop-inline">
                            <div className="mini-progress" style={{ flex: 1 }}>
                              <div
                                className="mini-progress-fill"
                                style={{
                                  width: `${pct}%`,
                                  background: barColor,
                                }}
                              />
                            </div>
                            <span className="mono" style={{ width: 42, textAlign: "right" }}>
                              {pct.toFixed(1)}%
                            </span>
                          </div>
                        </td>
                        <td className="mono" style={{ whiteSpace: "nowrap" }}>
                          {formatJobDuration(job)}
                        </td>
                        <td className="queue-col-telemetry">
                          <div className="queue-telemetry-collapsed">
                            {hasExpandableContent &&
                              (isExpanded ? (
                                <ChevronDown size={13} className="queue-expand-chevron" />
                              ) : (
                                <ChevronRight size={13} className="queue-expand-chevron" />
                              ))}
                            <span className="mono queue-telemetry-single-line">
                              {nodeLabel}
                              {runningStats ? ` • ${runningStats}` : ""}
                              {singleLineError && (
                                <span className="queue-error-inline"> — {singleLineError}</span>
                              )}
                            </span>
                          </div>
                        </td>
                        <td className="queue-col-actions" onClick={(e) => e.stopPropagation()}>
                          <div className="prop-inline">
                            {job.status === "queued" && (
                              <button
                                className="btn btn-sm btn-primary"
                                onClick={() => void handleForceStart(job)}
                                title={t("queue.forceStartTooltip")}
                              >
                                <Play size={12} />
                              </button>
                            )}
                            {(job.status === "queued" || job.status === "running") && (
                              <button
                                className="btn btn-sm btn-danger"
                                onClick={() => void handleCancel(job)}
                                title={t("queue.cancelTooltip")}
                              >
                                <Square size={12} />
                                <span>{t("common.cancel")}</span>
                              </button>
                            )}
                            {job.output_path && (
                              <button
                                className="btn btn-sm"
                                onClick={() => void handleOpenExplorer(job.output_path!)}
                                title={t("queue.showInExplorer")}
                              >
                                <FolderOpen size={12} />
                              </button>
                            )}
                          </div>
                        </td>
                      </tr>

                      {isExpanded && (
                        <tr
                          className="queue-detail-row"
                          onClick={(e) => e.stopPropagation()}
                          onContextMenu={(e) => openJobRowContextMenu(e, job)}
                        >
                          <td colSpan={6}>
                            <div className="queue-detail-drawer">
                              <div className="queue-detail-header">
                                <div className="queue-detail-title-wrap">
                                  {job.total_nodes > 0 && (
                                    <span className="badge badge-info mono">
                                      {t("queue.detail.stepProgress", {
                                        current: currentStepNum,
                                        total: job.total_nodes,
                                      })}
                                    </span>
                                  )}
                                  <span className="mono queue-detail-node-label">
                                    {nodeLabel !== "-"
                                      ? nodeLabel
                                      : job.output_path ?? job.job_id}
                                  </span>
                                </div>
                                <div className="prop-inline" style={{ gap: 8 }}>
                                  <span className="mono queue-detail-elapsed">
                                    {formatJobDuration(job)}
                                  </span>
                                  {job.error && (
                                    <button
                                      type="button"
                                      className="btn btn-sm"
                                      title={t("queue.ctx.copyErrorMsg")}
                                      onClick={() =>
                                        copyText(job.error!, t("queue.ctx.errorMsgLabel"))
                                      }
                                    >
                                      <Copy size={11} />
                                      <span>{t("common.copy")}</span>
                                    </button>
                                  )}
                                </div>
                              </div>

                              {(job.status === "running" ||
                                job.status === "failed" ||
                                job.status === "cancelled") && (
                                <div className="queue-adv-progress-block">
                                  <div className="queue-adv-progress-meta">
                                    <span className="queue-adv-progress-label">
                                      {job.status === "running"
                                        ? t("queue.detail.activeNode")
                                        : t("queue.col.progress")}
                                    </span>
                                    <div className="prop-inline" style={{ gap: 10 }}>
                                      {tel?.processed_ms != null && tel?.total_ms != null && (
                                        <span className="mono queue-detail-timecode">
                                          {formatDurationMs(tel.processed_ms)} /{" "}
                                          {formatDurationMs(tel.total_ms)}
                                        </span>
                                      )}
                                      <strong className="mono queue-adv-pct">
                                        {(job.status === "running" ? nodePct : pct).toFixed(1)}%
                                      </strong>
                                    </div>
                                  </div>
                                  <div className="queue-adv-progress-track">
                                    <div
                                      className={`queue-adv-progress-fill ${
                                        job.status === "running" ? "is-running" : ""
                                      }`}
                                      style={{
                                        width: `${job.status === "running" ? nodePct : pct}%`,
                                        backgroundColor: barColor,
                                      }}
                                    />
                                  </div>
                                  {job.total_nodes > 1 && job.status === "running" && (
                                    <div className="queue-overall-strip">
                                      <span>
                                        {t("queue.detail.overallProgress", {
                                          percent: pct.toFixed(1),
                                          completed: job.completed_nodes,
                                          total: job.total_nodes,
                                        })}
                                      </span>
                                      <div className="queue-overall-mini-track">
                                        <div
                                          className="queue-overall-mini-fill"
                                          style={{ width: `${pct}%` }}
                                        />
                                      </div>
                                    </div>
                                  )}
                                </div>
                              )}

                              {(tel || tp != null || eta != null) && (
                                <div className="queue-kpi-grid">
                                  {(tel?.fps != null || tel?.speed != null) && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.fps")} / {t("queue.detail.speed")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        {tel?.fps != null ? formatFps(tel.fps) : "-"}
                                        {tel?.speed != null ? ` (${formatSpeed(tel.speed)})` : ""}
                                      </span>
                                    </div>
                                  )}
                                  {tel?.current_frame != null && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.frames")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        {tel.current_frame.toLocaleString()}
                                        {tel.total_frames != null
                                          ? ` / ~${tel.total_frames.toLocaleString()}`
                                          : ""}
                                      </span>
                                    </div>
                                  )}
                                  {tel?.bitrate_kbps != null && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.bitrate")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        {formatBitrateKbps(tel.bitrate_kbps)}
                                      </span>
                                    </div>
                                  )}
                                  {(tel?.output_size_bytes != null ||
                                    tel?.est_output_size_bytes != null) && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.outputSize")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        {tel.output_size_bytes != null
                                          ? formatBytes(tel.output_size_bytes)
                                          : "-"}
                                        {tel.est_output_size_bytes != null
                                          ? ` (${t("queue.detail.estSize", {
                                              size: formatBytes(tel.est_output_size_bytes),
                                            })})`
                                          : ""}
                                      </span>
                                    </div>
                                  )}
                                  {tp != null && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.throughput")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        {tp.toFixed(1)} MB/s
                                      </span>
                                    </div>
                                  )}
                                  {tel?.processed_ms != null && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.timecode")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        {formatDurationMs(tel.processed_ms)}
                                        {tel.total_ms != null
                                          ? ` / ${formatDurationMs(tel.total_ms)}`
                                          : ""}
                                      </span>
                                    </div>
                                  )}
                                  {eta != null && job.status === "running" && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.etaFinish")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        {formatEta(eta)}
                                        {finishClock ? ` (${finishClock})` : ""}
                                      </span>
                                    </div>
                                  )}
                                  {tel?.quality != null && (
                                    <div className="queue-kpi-card">
                                      <span className="queue-kpi-label">
                                        {t("queue.detail.quality")}
                                      </span>
                                      <span className="queue-kpi-value mono">
                                        q={tel.quality.toFixed(1)}
                                      </span>
                                    </div>
                                  )}
                                </div>
                              )}

                              {job.status === "running" &&
                                (fpsHistory.length >= 2 || throughputHistory.length >= 2) && (
                                  <div className="queue-sparklines-row">
                                    {fpsHistory.length >= 2 && (
                                      <SparklineChart
                                        values={fpsHistory}
                                        color="var(--accent-blue)"
                                        label={t("queue.detail.fpsTrend")}
                                        currentText={formatFps(fpsHistory[fpsHistory.length - 1])}
                                        avgText={t("queue.detail.avg", {
                                          value: formatFps(avgFps),
                                        })}
                                      />
                                    )}
                                    {throughputHistory.length >= 2 && (
                                      <SparklineChart
                                        values={throughputHistory}
                                        color="var(--accent-green)"
                                        label={t("queue.detail.throughputTrend")}
                                        currentText={`${throughputHistory[
                                          throughputHistory.length - 1
                                        ].toFixed(1)} MB/s`}
                                        avgText={t("queue.detail.avg", {
                                          value: `${(avgTp ?? 0).toFixed(1)} MB/s`,
                                        })}
                                      />
                                    )}
                                  </div>
                                )}

                              {job.error && (
                                <div className="queue-error-expanded mono">{job.error}</div>
                              )}
                            </div>
                          </td>
                        </tr>
                      )}
                    </React.Fragment>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </div>

      {/* Live Log Console */}
      {showLogs && (
        <div className="panel-box" style={{ flex: "1 1 45%" }}>
          <div className="panel-header">
            <span>
              {t("queue.logsHeader", {
                count: filteredLogs.length,
                filter: selectedJobFilterLabel
                  ? t("queue.logsFilterSuffix", { jobId: selectedJobFilterLabel })
                  : "",
              })}
            </span>
            <div className="panel-header-actions">
              <select
                value={levelFilter}
                onChange={(e) => setLevelFilter(e.target.value as "all" | LogLevel)}
              >
                <option value="all">{t("queue.allLevels")}</option>
                <option value="info">Info</option>
                <option value="warn">Warn</option>
                <option value="error">Error</option>
                <option value="debug">Debug</option>
              </select>
              <button className="btn btn-sm" onClick={onClearLogs}>
                <Trash2 size={12} />
                <span>{t("queue.clear")}</span>
              </button>
            </div>
          </div>
          <div
            className="table-scroll"
            style={{ padding: 8 }}
            onContextMenu={(e) => openLogsContextMenu(e)}
          >
            {filteredLogs.length === 0 ? (
              <div style={{ color: "var(--text-muted)" }}>{t("queue.noLogs")}</div>
            ) : (
              filteredLogs.map((l) => {
                const formattedLine = `[${l.time}] [${l.jobId}] ${l.nodeId ? `[${l.nodeId}] ` : ""}${l.message}`;
                return (
                  <div
                    key={l.id}
                    className={`mono log-line log-level-${l.level}`}
                    onContextMenu={(e) => openLogsContextMenu(e, formattedLine)}
                  >
                    {formattedLine}
                  </div>
                );
              })
            )}
          </div>
        </div>
      )}
    </div>
  );
};
