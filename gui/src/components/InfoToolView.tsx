import React, { useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import {
  Activity,
  ChevronDown,
  ChevronRight,
  Copy,
  FileSearch,
  FolderOpen,
  Loader2,
  Scan,
  ShieldAlert,
  Square,
} from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type {
  AnalysisProgressEvent,
  AutoCropResult,
  DvFelAnalysis,
  DynamicHdrStats,
  MediaGraph,
  Track,
} from "../types/ipc";
import { DynamicHdrDiagnosticsPanel } from "./DynamicHdrDiagnosticsPanel";
import {
  extractErrorMessage,
  formatBitrate,
  formatBytes,
  formatContainerLabel,
  formatCropHwaccelLabel,
  formatDurationMs,
  formatElapsedMs,
  formatEta,
  formatRational,
  getTrackBadges,
} from "../utils/format";

interface InfoToolViewProps {
  isActive?: boolean;
  initialPath?: string | null;
  onInitialPathConsumed?: () => void;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

function padMiKey(key: string): string {
  return key.padEnd(41, " ");
}

function formatFallbackTrackText(tr: Track, graph?: MediaGraph): string {
  const lines: string[] = [];
  const header =
    tr.details.type === "video"
      ? "Video"
      : tr.details.type === "audio"
        ? "Audio"
        : tr.details.type === "chapters"
          ? "Menu"
          : "Text";
  lines.push(header);
  if (tr.container_track_id != null) {
    lines.push(`${padMiKey("ID")}: ${tr.container_track_id}`);
  }
  lines.push(`${padMiKey("Format")}: ${tr.codec_name}`);
  lines.push(`${padMiKey("Codec ID")}: ${tr.codec_id}`);
  if (tr.bitrate_bps != null) {
    lines.push(`${padMiKey("Bit rate")}: ${formatBitrate(tr.bitrate_bps)}`);
  }
  if (tr.details.type === "video") {
    lines.push(`${padMiKey("Width")}: ${tr.details.width} pixels`);
    lines.push(`${padMiKey("Height")}: ${tr.details.height} pixels`);
    if (tr.details.frame_rate) {
      lines.push(`${padMiKey("Frame rate")}: ${formatRational(tr.details.frame_rate)} FPS`);
    }
    if (tr.details.bit_depth != null) {
      lines.push(`${padMiKey("Bit depth")}: ${tr.details.bit_depth} bits`);
    }
    if (tr.details.color_primaries) {
      lines.push(`${padMiKey("Color primaries")}: ${tr.details.color_primaries}`);
    }
    if (tr.details.transfer_characteristics) {
      lines.push(`${padMiKey("Transfer characteristics")}: ${tr.details.transfer_characteristics}`);
    }
    if (tr.details.matrix_coefficients) {
      lines.push(`${padMiKey("Matrix coefficients")}: ${tr.details.matrix_coefficients}`);
    }
  } else if (tr.details.type === "audio") {
    lines.push(`${padMiKey("Channel(s)")}: ${tr.details.channels} channels`);
    if (tr.details.channel_layout) {
      lines.push(`${padMiKey("Channel layout")}: ${tr.details.channel_layout}`);
    }
    if (tr.details.sample_rate_hz != null) {
      lines.push(`${padMiKey("Sampling rate")}: ${(tr.details.sample_rate_hz / 1000).toFixed(1)} kHz`);
    }
  } else if (tr.details.type === "chapters") {
    lines.push(`${padMiKey("Chapter count")}: ${tr.details.count}`);
    lines.push(`${padMiKey("Chapter format")}: ${tr.details.format}`);
    if (graph?.chapters?.length) {
      for (const ch of graph.chapters) {
        const totalSec = Math.floor(ch.start_ms / 1000);
        const ms = ch.start_ms % 1000;
        const h = Math.floor(totalSec / 3600);
        const m = Math.floor((totalSec % 3600) / 60);
        const s = totalSec % 60;
        const ts = `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}.${String(ms).padStart(3, "0")}`;
        lines.push(`${padMiKey(ts)}: ${ch.language ? `${ch.language}:` : ""}${ch.title}`);
      }
    }
  }
  if (tr.language) {
    lines.push(`${padMiKey("Language")}: ${tr.language}`);
  }
  if (tr.title) {
    lines.push(`${padMiKey("Title")}: ${tr.title}`);
  }
  if (tr.details.type !== "chapters") {
    lines.push(`${padMiKey("Default")}: ${tr.is_default ? "Yes" : "No"}`);
    lines.push(`${padMiKey("Forced")}: ${tr.is_forced ? "Yes" : "No"}`);
  }
  return lines.join("\n");
}

function buildFullMediaInfoReport(g: MediaGraph): string {
  const parts: string[] = [];
  if (g.mediainfo_general_text) {
    parts.push(g.mediainfo_general_text);
  }
  for (const tr of g.tracks) {
    parts.push(tr.mediainfo_text ?? formatFallbackTrackText(tr, g));
  }
  return parts.join("\n\n");
}

function renderMediaInfoBlock(text: string): React.ReactNode {
  const lines = text.split("\n");
  return (
    <pre className="mediainfo-pre">
      {lines.map((line, idx) => {
        const sepIdx = line.indexOf(" : ");
        if (idx === 0 && sepIdx < 0) {
          return (
            <React.Fragment key={idx}>
              <span className="mi-section-title">{line}</span>
              {idx < lines.length - 1 ? "\n" : null}
            </React.Fragment>
          );
        }
        if (sepIdx >= 0) {
          const k = line.slice(0, sepIdx);
          const v = line.slice(sepIdx + 3);
          return (
            <React.Fragment key={idx}>
              <span className="mi-key">{k}</span>
              <span className="mi-sep"> : </span>
              <span className="mi-val">{v}</span>
              {idx < lines.length - 1 ? "\n" : null}
            </React.Fragment>
          );
        }
        return (
          <React.Fragment key={idx}>
            {line}
            {idx < lines.length - 1 ? "\n" : null}
          </React.Fragment>
        );
      })}
    </pre>
  );
}

export const InfoToolView: React.FC<InfoToolViewProps> = ({
  isActive = true,
  initialPath,
  onInitialPathConsumed,
  onNotify,
}) => {
  const { t, formatTrackKind } = useI18n();
  const isActiveRef = useRef(isActive);
  isActiveRef.current = isActive;
  const [targetPath, setTargetPath] = useState("");
  const [graph, setGraph] = useState<MediaGraph | null>(null);
  const [cropResult, setCropResult] = useState<AutoCropResult | null>(null);
  const [hdrStats, setHdrStats] = useState<DynamicHdrStats | null>(null);
  const [felResult, setFelResult] = useState<DvFelAnalysis | null>(null);
  const [felDeepScan, setFelDeepScan] = useState(false);
  const [felPixelVerify, setFelPixelVerify] = useState(false);
  const [felSamplesOpen, setFelSamplesOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [activeOp, setActiveOp] = useState<string | null>(null);
  const [liveProgress, setLiveProgress] = useState<AnalysisProgressEvent | null>(null);
  const [opStartedAt, setOpStartedAt] = useState<number | null>(null);
  const [opElapsedMs, setOpElapsedMs] = useState(0);
  const [expandedTracks, setExpandedTracks] = useState<Set<number>>(() => new Set());
  const [showGeneralDetails, setShowGeneralDetails] = useState(false);
  const [cancellingOp, setCancellingOp] = useState(false);
  const cancelRequestedRef = useRef(false);

  const beginOp = (opKey: string) => {
    cancelRequestedRef.current = false;
    setCancellingOp(false);
    setBusy(true);
    setActiveOp(opKey);
    setLiveProgress(null);
    setOpStartedAt(Date.now());
    setOpElapsedMs(0);
  };

  const endOp = () => {
    cancelRequestedRef.current = false;
    setCancellingOp(false);
    setBusy(false);
    setActiveOp(null);
    setLiveProgress(null);
    setOpStartedAt(null);
    setOpElapsedMs(0);
  };

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    ipcApi
      .onAnalysisProgress((ev) => {
        if (
          ev.operation === "export_dynamic_hdr_plot" ||
          ev.operation === "edit_rpu_metadata"
        ) {
          return;
        }
        setLiveProgress(ev);
      })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  }, []);

  useEffect(() => {
    if (!busy || opStartedAt == null) return;
    const id = window.setInterval(() => {
      setOpElapsedMs(Date.now() - opStartedAt);
    }, 500);
    return () => window.clearInterval(id);
  }, [busy, opStartedAt]);

  const inspectFile = async (path: string) => {
    if (!path.trim()) return;
    setTargetPath(path);
    setCropResult(null);
    setHdrStats(null);
    setFelResult(null);
    setFelSamplesOpen(false);
    setExpandedTracks(new Set());
    setShowGeneralDetails(false);
    beginOp("probe");
    try {
      const res = await ipcApi.probe(path);
      setGraph(res);
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      endOp();
    }
  };

  const inspectFileRef = useRef(inspectFile);
  inspectFileRef.current = inspectFile;

  useEffect(() => {
    if (initialPath) {
      void inspectFileRef.current(initialPath);
      onInitialPathConsumed?.();
    }
  }, [initialPath, onInitialPathConsumed]);

  useEffect(() => {
    if (!isActive) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    getCurrentWebview()
      .onDragDropEvent((event) => {
        if (!isActiveRef.current) return;
        if (event.payload.type === "drop" && event.payload.paths?.[0]) {
          void inspectFileRef.current(event.payload.paths[0]);
        }
      })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  }, [isActive]);

  const browseFile = async () => {
    const picked = await open({
      multiple: false,
      title: t("info.selectFileTitle"),
    });
    if (typeof picked === "string" && picked) {
      await inspectFile(picked);
    }
  };

  const runCropDetect = async () => {
    if (!targetPath.trim()) return;
    beginOp("crop_detect");
    try {
      const res = await ipcApi.cropDetect(targetPath);
      setCropResult(res);
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      endOp();
    }
  };

  const runDynamicHdrStats = async () => {
    if (!targetPath.trim()) return;
    beginOp("inspect_dynamic_hdr_stats");
    try {
      const res = await ipcApi.inspectDynamicHdrStats(targetPath);
      setHdrStats(res);
    } catch (err) {
      const msg = extractErrorMessage(err, t("common.unexpectedError"));
      if (cancelRequestedRef.current || msg.toLowerCase().includes("cancelled by user")) {
        onNotify("info", t("info.analysisAborted"));
      } else {
        onNotify("error", msg);
      }
    } finally {
      endOp();
    }
  };

  const abortDynamicHdrStats = async () => {
    cancelRequestedRef.current = true;
    setCancellingOp(true);
    try {
      await ipcApi.cancelAnalysis(liveProgress?.request_id ?? null);
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const runFelCheck = async () => {
    if (!targetPath.trim()) return;
    beginOp("inspect_dv_fel");
    try {
      const res = await ipcApi.inspectDvFel(targetPath, felDeepScan, felPixelVerify);
      setFelResult(res);
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      endOp();
    }
  };

  const toggleTrack = (index: number) => {
    setExpandedTracks((prev) => {
      const next = new Set(prev);
      if (next.has(index)) {
        next.delete(index);
      } else {
        next.add(index);
      }
      return next;
    });
  };

  const expandAllTracks = () => {
    if (!graph) return;
    setExpandedTracks(new Set(graph.tracks.map((tr) => tr.index)));
  };

  const collapseAllTracks = () => {
    setExpandedTracks(new Set());
  };

  return (
    <div className="view-page info-tool-page">
      <div className="view-toolbar">
        <div className="prop-inline" style={{ flex: 1 }}>
          <FileSearch size={16} />
          <input
            type="text"
            className="mono"
            style={{ flex: 1 }}
            value={targetPath}
            placeholder={t("info.inputPlaceholder")}
            onChange={(e) => setTargetPath(e.target.value)}
          />
        </div>
        <div className="prop-inline">
          <button className="btn" disabled={busy} onClick={browseFile}>
            <FolderOpen size={14} />
            <span>{t("common.browse")}</span>
          </button>
          <button
            className="btn btn-primary"
            disabled={busy || !targetPath.trim()}
            onClick={() => void inspectFile(targetPath)}
          >
            <span>{t("info.analyze")}</span>
          </button>
          <button
            className="btn"
            disabled={busy || !targetPath.trim()}
            onClick={runCropDetect}
          >
            <Scan size={14} />
            <span>{t("info.autoCropCuda")}</span>
          </button>
          <button
            className="btn"
            disabled={busy || !targetPath.trim()}
            onClick={() => void runDynamicHdrStats()}
          >
            {activeOp === "inspect_dynamic_hdr_stats" ? (
              <Loader2 size={14} className="icon-spin" />
            ) : (
              <Activity size={14} />
            )}
            <span>{t("info.dynamicHdrStats")}</span>
          </button>
          <button
            className="btn"
            disabled={busy || !targetPath.trim()}
            onClick={() => void runFelCheck()}
          >
            {activeOp === "inspect_dv_fel" ? (
              <Loader2 size={14} className="icon-spin" />
            ) : (
              <ShieldAlert size={14} />
            )}
            <span>
              {activeOp === "inspect_dv_fel"
                ? t("info.felChecking")
                : t("info.checkComplexFel")}
            </span>
          </button>
          <label className="prop-inline" style={{ fontSize: 11 }}>
            <input
              type="checkbox"
              disabled={busy}
              checked={felDeepScan}
              onChange={(e) => setFelDeepScan(e.target.checked)}
            />
            <span>{t("info.felDeepScan")}</span>
          </label>
          <label className="prop-inline" style={{ fontSize: 11 }}>
            <input
              type="checkbox"
              disabled={busy}
              checked={felPixelVerify}
              onChange={(e) => setFelPixelVerify(e.target.checked)}
            />
            <span>{t("info.felPixelVerify")}</span>
          </label>
        </div>
      </div>

      {busy && activeOp && (
        <div className="analysis-progress-card">
          <div className="analysis-progress-top">
            <div className="analysis-progress-title">
              <Loader2 size={14} className="icon-spin" />
              <span>
                {activeOp === "inspect_dv_fel"
                  ? t("info.checkComplexFel")
                  : activeOp === "inspect_dynamic_hdr_stats"
                    ? t("info.dynamicHdrStats")
                    : activeOp === "crop_detect"
                      ? t("info.autoCropCuda")
                      : t("info.analyze")}
              </span>
            </div>
            <div className="analysis-progress-stats mono">
              {liveProgress?.percent != null && (
                <strong>{liveProgress.percent.toFixed(1)}%</strong>
              )}
              {liveProgress?.throughput_mb_s != null &&
                liveProgress.throughput_mb_s > 0 && (
                  <span>{liveProgress.throughput_mb_s.toFixed(1)} MB/s</span>
                )}
              {liveProgress?.eta_seconds != null && (
                <span>ETA {formatEta(liveProgress.eta_seconds)}</span>
              )}
              <span>
                {t("info.progressElapsed", {
                  elapsed: formatElapsedMs(opElapsedMs, true),
                })}
              </span>
              {activeOp === "inspect_dynamic_hdr_stats" && (
                <button
                  type="button"
                  className="btn btn-sm btn-danger"
                  disabled={cancellingOp}
                  onClick={() => void abortDynamicHdrStats()}
                >
                  <Square size={12} />
                  <span>
                    {cancellingOp ? t("info.abortingOperation") : t("info.abortOperation")}
                  </span>
                </button>
              )}
            </div>
          </div>
          <div className="analysis-progress-track">
            {liveProgress?.percent != null ? (
              <div
                className="analysis-progress-fill"
                style={{ width: `${Math.min(100, Math.max(0, liveProgress.percent))}%` }}
              />
            ) : (
              <div className="analysis-progress-fill indeterminate" />
            )}
          </div>
          <div className="analysis-progress-msg mono">
            {liveProgress?.message ?? t("info.progressWorking")}
          </div>
        </div>
      )}

      {cropResult && (
        <div className="alert-box ok">
          <strong>Auto-Crop ({formatCropHwaccelLabel(cropResult)}):</strong>{" "}
          {t("info.cropResultSummary", {
            sw: cropResult.source_width,
            sh: cropResult.source_height,
            aw: cropResult.active_width,
            ah: cropResult.active_height,
            top: cropResult.crop.top,
            bottom: cropResult.crop.bottom,
            left: cropResult.crop.left,
            right: cropResult.crop.right,
            samples: cropResult.samples_analyzed,
          })}
        </div>
      )}

      {felResult && (
        <div className="panel-box fel-card">
          <div className="panel-header">
            <div className="prop-inline">
              <ShieldAlert size={14} />
              <span>{t("info.felCardTitle")}</span>
              <span
                className={`badge ${
                  felResult.classification === "complex_fel"
                    ? "badge-err"
                    : felResult.classification === "simple_fel" || felResult.classification === "mel"
                      ? "badge-hdr"
                      : "badge-info"
                }`}
              >
                {felResult.classification === "complex_fel"
                  ? "Complex FEL"
                  : felResult.classification === "simple_fel"
                    ? "Simple FEL"
                    : felResult.classification === "mel"
                      ? "MEL"
                      : felResult.classification === "not_profile7"
                        ? "Not P7"
                        : "Unknown"}
              </span>
            </div>
            <span className="mono" style={{ fontSize: 11, color: "var(--text-muted)" }}>
              {felResult.deep_scan ? "Deep Scan" : "Quick (10 windows)"}
              {felResult.pixel_verified ? " · Pixel Verified" : ""} ·{" "}
              {felResult.total_frames_sampled} frames
            </span>
          </div>
          <div className="prop-section-body">
            <div>{felResult.summary}</div>
            <div className="hdr-meta-strip mono">
              <span>Profile: {felResult.source_profile ?? "?"}</span>
              <span>EL: {felResult.el_type ?? "-"}</span>
              <span>
                Peak L1: {felResult.global_l1_max_nits?.toFixed(0) ?? "-"} nits
              </span>
              <span>
                BL Peak: {felResult.bl_declared_peak_nits?.toFixed(0) ?? "1000"} nits
              </span>
              <span>
                Excess: {felResult.peak_excess_nits?.toFixed(0) ?? "0"} nits
              </span>
              <span>Mapping: {felResult.has_non_identity_mapping ? "YES" : "NO"}</span>
              <span>MMR: {felResult.has_mmr_chroma ? "YES" : "NO"}</span>
              <span>Active NLQ: {felResult.has_active_nlq ? "YES" : "NO"}</span>
              {felResult.max_pixel_delta != null && (
                <span>Pixel Delta: {felResult.max_pixel_delta.toFixed(4)}</span>
              )}
            </div>
            {felResult.warnings.length > 0 && (
              <div className="alert-box warn">{felResult.warnings.join(" | ")}</div>
            )}
            {felResult.samples.length > 0 && (
              <div>
                <button
                  className="btn btn-sm"
                  onClick={() => setFelSamplesOpen((prev) => !prev)}
                >
                  {felSamplesOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                  <span>
                    {t("info.felSamplesToggle", { count: felResult.samples.length })}
                  </span>
                </button>
                {felSamplesOpen && (
                  <div className="table-scroll" style={{ maxHeight: 200, marginTop: 6 }}>
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>Time (s)</th>
                          <th>Frames</th>
                          <th>L1 Min</th>
                          <th>L1 Avg</th>
                          <th>L1 Max</th>
                          <th>Map / MMR / NLQ</th>
                          <th>Complex</th>
                        </tr>
                      </thead>
                      <tbody>
                        {felResult.samples.map((s, idx) => (
                          <tr key={idx}>
                            <td className="mono">{s.timestamp_sec?.toFixed(1) ?? "-"}</td>
                            <td className="mono">{s.frame_count}</td>
                            <td className="mono">{s.l1_min_nits.toFixed(2)}</td>
                            <td className="mono">{s.l1_avg_nits.toFixed(2)}</td>
                            <td className="mono">{s.l1_max_nits.toFixed(1)}</td>
                            <td className="mono">
                              {s.has_non_identity_mapping ? "M" : "-"} /{" "}
                              {s.has_mmr_chroma ? "R" : "-"} / {s.has_active_nlq ? "N" : "-"}
                            </td>
                            <td>
                              <span
                                className={`badge ${s.is_complex ? "badge-err" : "badge-hdr"}`}
                              >
                                {s.is_complex ? "YES" : "NO"}
                              </span>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      )}

      {hdrStats && (
        <DynamicHdrDiagnosticsPanel
          filePath={targetPath}
          stats={hdrStats}
          onNotify={onNotify}
        />
      )}

      {!graph ? (
        <div className="panel-box info-empty-panel">
          <div className="empty-drop-hint">
            <FileSearch size={30} />
            <div>{t("info.emptyHint")}</div>
          </div>
        </div>
      ) : (
        <div className="info-graph-stack">
          <div className="panel-box">
            <div className="panel-header">
              <span>
                {t("info.containerSummary", {
                  container: formatContainerLabel(graph.container, t),
                })}
              </span>
              <div className="panel-header-actions">
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    const txt = buildFullMediaInfoReport(graph);
                    void navigator.clipboard.writeText(txt);
                    onNotify("info", t("common.copiedToClipboard", { label: "MediaInfo (.txt)" }));
                  }}
                >
                  <Copy size={13} />
                  <span>{t("info.copyFullMediaInfo")}</span>
                </button>
                <button
                  className="btn btn-sm"
                  onClick={() => {
                    void navigator.clipboard.writeText(JSON.stringify(graph, null, 2));
                    onNotify("info", t("common.copiedToClipboard", { label: "MediaGraph JSON" }));
                  }}
                >
                  <Copy size={13} />
                  <span>{t("info.copyMediaGraph")}</span>
                </button>
              </div>
            </div>
            <div className="prop-section-body">
              <div className="prop-grid-4">
                <div>
                  <div className="prop-label">{t("info.size")}</div>
                  <div className="mono">{formatBytes(graph.file_size_bytes)}</div>
                </div>
                <div>
                  <div className="prop-label">{t("info.duration")}</div>
                  <div className="mono">{formatDurationMs(graph.duration_ms)}</div>
                </div>
                <div>
                  <div className="prop-label">{t("info.totalBitrate")}</div>
                  <div className="mono">{formatBitrate(graph.overall_bitrate_bps)}</div>
                </div>
                <div>
                  <div className="prop-label">{t("info.chaptersAttachments")}</div>
                  <div className="mono">
                    {t("info.chaptersAttachmentsValue", {
                      chapters: graph.chapters.length,
                      attachments: graph.attachments_count,
                    })}
                  </div>
                </div>
              </div>
              {graph.mediainfo_general_text && (
                <div>
                  <button
                    className="btn btn-sm"
                    style={{ marginTop: 4 }}
                    onClick={() => setShowGeneralDetails((prev) => !prev)}
                  >
                    {showGeneralDetails ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                    <span>{t("info.generalDetailsToggle")}</span>
                  </button>
                  {showGeneralDetails && (
                    <div className="track-mediainfo-drawer" style={{ marginTop: 8 }}>
                      <div className="track-mediainfo-drawer-header">
                        <span className="mono">MediaInfo — General</span>
                        <button
                          type="button"
                          className="btn btn-sm"
                          onClick={() => {
                            void navigator.clipboard
                              .writeText(graph.mediainfo_general_text ?? "")
                              .then(() =>
                                onNotify(
                                  "info",
                                  t("common.copiedToClipboard", { label: "MediaInfo — General" })
                                )
                              )
                              .catch(() => onNotify("error", t("common.clipboardCopyFailed")));
                          }}
                        >
                          <Copy size={12} />
                          <span>{t("info.copyGeneralMediaInfo")}</span>
                        </button>
                      </div>
                      {renderMediaInfoBlock(graph.mediainfo_general_text)}
                    </div>
                  )}
                </div>
              )}
              {graph.probe_warnings.length > 0 && (
                <div className="alert-box warn">
                  {graph.probe_warnings.join(" | ")}
                </div>
              )}
            </div>
          </div>

          <div className="panel-box info-tracks-panel">
            <div className="panel-header">
              <div className="prop-inline">
                <span>{t("info.detectedTracks", { count: graph.tracks.length })}</span>
                <span style={{ fontSize: 11, fontWeight: 400, color: "var(--text-muted)" }}>
                  — {t("info.clickTrackHint")}
                </span>
              </div>
              <div className="panel-header-actions">
                <button
                  className="btn btn-sm"
                  disabled={graph.tracks.length === 0}
                  onClick={expandAllTracks}
                >
                  <span>{t("info.expandAll")}</span>
                </button>
                <button
                  className="btn btn-sm"
                  disabled={expandedTracks.size === 0}
                  onClick={collapseAllTracks}
                >
                  <span>{t("info.collapseAll")}</span>
                </button>
              </div>
            </div>
            <div className="table-scroll">
              <table className="data-table info-tracks-table">
                <colgroup>
                  <col style={{ width: 28 }} />
                  <col style={{ width: 38 }} />
                  <col style={{ width: 88 }} />
                  <col style={{ width: "22%" }} />
                  <col style={{ width: 72 }} />
                  <col style={{ width: 96 }} />
                  <col />
                  <col style={{ width: 120 }} />
                </colgroup>
                <thead>
                  <tr>
                    <th style={{ width: 26 }} />
                    <th>#</th>
                    <th>{t("info.col.type")}</th>
                    <th>{t("info.col.codec")}</th>
                    <th>{t("info.col.language")}</th>
                    <th>{t("info.col.bitrate")}</th>
                    <th>{t("info.col.fpsDetails")}</th>
                    <th>{t("info.col.flags")}</th>
                  </tr>
                </thead>
                <tbody>
                  {graph.tracks.map((tr) => {
                    const isExpanded = expandedTracks.has(tr.index);
                    const detailText = tr.mediainfo_text ?? formatFallbackTrackText(tr, graph);
                    return (
                      <React.Fragment key={tr.index}>
                        <tr
                          className={`track-expand-row ${isExpanded ? "expanded" : ""}`}
                          onClick={() => toggleTrack(tr.index)}
                        >
                          <td style={{ textAlign: "center", color: "var(--text-secondary)" }}>
                            {isExpanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                          </td>
                          <td className="mono">{tr.index}</td>
                          <td>{formatTrackKind(tr.kind)}</td>
                          <td>
                            <div>{tr.codec_name}</div>
                            <div className="mono" style={{ fontSize: 11, color: "var(--text-muted)" }}>
                              {tr.codec_id}
                            </div>
                          </td>
                          <td className="mono">{tr.language ?? "und"}</td>
                          <td className="mono">{formatBitrate(tr.bitrate_bps)}</td>
                          <td>
                            <div className="badge-row">
                              {getTrackBadges(tr, t).map((b, i) => (
                                <span key={i} className={`badge badge-${b.tone}`}>
                                  {b.label}
                                </span>
                              ))}
                              {tr.details.type === "video" && tr.details.frame_rate && (
                                <span className="badge badge-info">
                                  {formatRational(tr.details.frame_rate)}
                                </span>
                              )}
                            </div>
                          </td>
                          <td className="mono">
                            {[
                              tr.is_default ? "default" : null,
                              tr.is_forced ? "forced" : null,
                              tr.delay_ms !== 0 ? `delay:${tr.delay_ms}ms` : null,
                            ]
                              .filter(Boolean)
                              .join(", ") || "-"}
                          </td>
                        </tr>
                        {isExpanded && (
                          <tr className="track-detail-row">
                            <td colSpan={8}>
                              <div className="track-mediainfo-drawer">
                                <div className="track-mediainfo-drawer-header">
                                  <span className="mono">
                                    MediaInfo — {formatTrackKind(tr.kind)} #{tr.index}
                                  </span>
                                  <div className="panel-header-actions">
                                    <button
                                      type="button"
                                      className="btn btn-sm"
                                      onClick={(e) => {
                                        e.stopPropagation();
                                        void navigator.clipboard
                                          .writeText(detailText)
                                          .then(() =>
                                            onNotify(
                                              "info",
                                              t("common.copiedToClipboard", {
                                                label: `MediaInfo #${tr.index}`,
                                              })
                                            )
                                          )
                                          .catch(() =>
                                            onNotify("error", t("common.clipboardCopyFailed"))
                                          );
                                      }}
                                    >
                                      <Copy size={12} />
                                      <span>{t("info.copyTrackMediaInfo")}</span>
                                    </button>
                                    <button
                                      type="button"
                                      className="btn btn-sm"
                                      onClick={(e) => {
                                        e.stopPropagation();
                                        void navigator.clipboard
                                          .writeText(JSON.stringify(tr, null, 2))
                                          .then(() =>
                                            onNotify(
                                              "info",
                                              t("common.copiedToClipboard", {
                                                label: `Track #${tr.index} JSON`,
                                              })
                                            )
                                          )
                                          .catch(() =>
                                            onNotify("error", t("common.clipboardCopyFailed"))
                                          );
                                      }}
                                    >
                                      <Copy size={12} />
                                      <span>{t("info.copyTrackJson")}</span>
                                    </button>
                                  </div>
                                </div>
                                {renderMediaInfoBlock(detailText)}
                              </div>
                            </td>
                          </tr>
                        )}
                      </React.Fragment>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
