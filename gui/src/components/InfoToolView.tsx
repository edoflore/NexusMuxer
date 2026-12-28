import React, { useCallback, useEffect, useRef, useState } from "react";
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
  Plus,
  Scan,
  ShieldAlert,
  Square,
  Upload,
  X,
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
  basename,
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
  makeUid,
} from "../utils/format";

interface InfoToolViewProps {
  isActive?: boolean;
  initialPath?: string | null;
  onInitialPathConsumed?: () => void;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

interface PendingInspectRequest {
  path: string;
  nonce: string;
}

interface InfoTabMeta {
  id: string;
  targetPath: string;
  graphPath: string | null;
  hasGraph: boolean;
  busy: boolean;
  activeOp: string | null;
  pendingInspect: PendingInspectRequest | null;
}

interface InfoTabPaneProps {
  tabId: string;
  isVisible: boolean;
  pendingInspect: PendingInspectRequest | null;
  onPendingInspectConsumed: (tabId: string, nonce: string) => void;
  onMetaChange: (
    tabId: string,
    meta: Pick<InfoTabMeta, "targetPath" | "graphPath" | "hasGraph" | "busy" | "activeOp">
  ) => void;
  claimRequestId: (tabId: string, requestId: string) => boolean;
  releaseRequestId: (tabId: string, requestId: string) => void;
  hasOtherRunningHdrStats: (tabId: string) => boolean;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

function createEmptyInfoTab(initialFilePath?: string | null): InfoTabMeta {
  const trimmed = initialFilePath?.trim() ? initialFilePath : "";
  return {
    id: makeUid("info_tab"),
    targetPath: trimmed,
    graphPath: null,
    hasGraph: false,
    busy: false,
    activeOp: null,
    pendingInspect: trimmed ? { path: trimmed, nonce: makeUid("insp") } : null,
  };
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
          : tr.details.type === "attachment"
            ? tr.details.is_cover_art
              ? "Cover Art"
              : "Attachment"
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
  } else if (tr.details.type === "attachment") {
    lines.push(`${padMiKey("File name")}: ${tr.details.file_name}`);
    if (tr.details.mime_type) {
      lines.push(`${padMiKey("MIME type")}: ${tr.details.mime_type}`);
    }
    if (tr.details.size_bytes != null) {
      lines.push(`${padMiKey("Size")}: ${tr.details.size_bytes} bytes`);
    }
    if (tr.details.width && tr.details.height) {
      lines.push(`${padMiKey("Dimensions")}: ${tr.details.width}x${tr.details.height}`);
    }
    if (tr.details.description) {
      lines.push(`${padMiKey("Description")}: ${tr.details.description}`);
    }
  }
  if (tr.language) {
    lines.push(`${padMiKey("Language")}: ${tr.language}`);
  }
  if (tr.title) {
    lines.push(`${padMiKey("Title")}: ${tr.title}`);
  }
  if (tr.details.type !== "chapters" && tr.details.type !== "attachment") {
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

const InfoTabPane = React.memo<InfoTabPaneProps>(({
  tabId,
  isVisible,
  pendingInspect,
  onPendingInspectConsumed,
  onMetaChange,
  claimRequestId,
  releaseRequestId,
  hasOtherRunningHdrStats,
  onNotify,
}) => {
  const { t, formatTrackKind } = useI18n();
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

  const mountedRef = useRef(true);
  const activeOpRef = useRef<string | null>(null);
  const requestIdRef = useRef<string | null>(null);
  const cancelRequestedRef = useRef(false);
  const lastHandledNonceRef = useRef<string | null>(null);
  const hasOtherRunningHdrStatsRef = useRef(hasOtherRunningHdrStats);
  hasOtherRunningHdrStatsRef.current = hasOtherRunningHdrStats;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      const reqId = requestIdRef.current;
      if (activeOpRef.current === "inspect_dynamic_hdr_stats") {
        if (reqId) {
          void ipcApi.cancelAnalysis(reqId).catch(() => {});
        } else if (!hasOtherRunningHdrStatsRef.current(tabId)) {
          void ipcApi.cancelAnalysis(null).catch(() => {});
        }
      }
      if (reqId) {
        releaseRequestId(tabId, reqId);
        requestIdRef.current = null;
      }
    };
  }, [tabId, releaseRequestId]);

  useEffect(() => {
    onMetaChange(tabId, {
      targetPath,
      graphPath: graph?.path ?? null,
      hasGraph: graph !== null,
      busy,
      activeOp,
    });
  }, [tabId, targetPath, graph, busy, activeOp, onMetaChange]);

  const beginOp = (opKey: string) => {
    cancelRequestedRef.current = false;
    requestIdRef.current = null;
    activeOpRef.current = opKey;
    setCancellingOp(false);
    setBusy(true);
    setActiveOp(opKey);
    setLiveProgress(null);
    setOpStartedAt(Date.now());
    setOpElapsedMs(0);
  };

  const endOp = () => {
    if (requestIdRef.current) {
      releaseRequestId(tabId, requestIdRef.current);
      requestIdRef.current = null;
    }
    activeOpRef.current = null;
    cancelRequestedRef.current = false;
    if (!mountedRef.current) return;
    setCancellingOp(false);
    setBusy(false);
    setActiveOp(null);
    setLiveProgress(null);
    setOpStartedAt(null);
    setOpElapsedMs(0);
  };

  useEffect(() => {
    if (!busy || !activeOp) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    ipcApi
      .onAnalysisProgress((ev) => {
        if (cancelled || !mountedRef.current) return;
        if (
          ev.operation === "export_dynamic_hdr_plot" ||
          ev.operation === "edit_rpu_metadata"
        ) {
          return;
        }
        if (ev.operation !== activeOpRef.current) return;
        if (!claimRequestId(tabId, ev.request_id)) return;
        requestIdRef.current = ev.request_id;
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
  }, [busy, activeOp, tabId, claimRequestId]);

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
      if (!mountedRef.current) return;
      setGraph(res);
    } catch (err) {
      if (!mountedRef.current) return;
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      endOp();
    }
  };

  const inspectFileRef = useRef(inspectFile);
  inspectFileRef.current = inspectFile;

  useEffect(() => {
    if (!pendingInspect) return;
    if (lastHandledNonceRef.current === pendingInspect.nonce) return;
    lastHandledNonceRef.current = pendingInspect.nonce;
    onPendingInspectConsumed(tabId, pendingInspect.nonce);
    void inspectFileRef.current(pendingInspect.path);
  }, [pendingInspect, tabId, onPendingInspectConsumed]);

  const browseFile = async () => {
    const picked = await open({
      multiple: false,
      title: t("info.selectFileTitle"),
    });
    if (!mountedRef.current) return;
    if (typeof picked === "string" && picked) {
      await inspectFile(picked);
    }
  };

  const runCropDetect = async () => {
    if (!targetPath.trim()) return;
    beginOp("crop_detect");
    try {
      const res = await ipcApi.cropDetect(targetPath);
      if (!mountedRef.current) return;
      setCropResult(res);
    } catch (err) {
      if (!mountedRef.current) return;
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
      if (!mountedRef.current) return;
      setHdrStats(res);
    } catch (err) {
      if (!mountedRef.current) return;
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
    const reqId = requestIdRef.current ?? liveProgress?.request_id ?? null;
    if (!reqId && hasOtherRunningHdrStatsRef.current(tabId)) {
      return;
    }
    cancelRequestedRef.current = true;
    setCancellingOp(true);
    try {
      await ipcApi.cancelAnalysis(reqId);
    } catch (err) {
      if (!mountedRef.current) return;
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const runFelCheck = async () => {
    if (!targetPath.trim()) return;
    beginOp("inspect_dv_fel");
    try {
      const res = await ipcApi.inspectDvFel(targetPath, felDeepScan, felPixelVerify);
      if (!mountedRef.current) return;
      setFelResult(res);
    } catch (err) {
      if (!mountedRef.current) return;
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
    <div
      className="view-page info-tool-page"
      style={{ display: isVisible ? "flex" : "none" }}
      aria-hidden={!isVisible}
    >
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
            onKeyDown={(e) => {
              if (e.key === "Enter" && !busy && targetPath.trim()) {
                e.preventDefault();
                void inspectFile(targetPath);
              }
            }}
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
          key={targetPath}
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
                          <td>
                            {tr.details.type === "attachment" && tr.details.is_cover_art
                              ? t("trackKind.coverArt")
                              : formatTrackKind(tr.kind)}
                          </td>
                          <td>
                            <div>{tr.codec_name}</div>
                            <div className="mono" style={{ fontSize: 11, color: "var(--text-muted)" }}>
                              {tr.codec_id}
                            </div>
                          </td>
                          <td className="mono">
                            {tr.kind === "attachment" ? "-" : (tr.language ?? "und")}
                          </td>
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
});

export const InfoToolView: React.FC<InfoToolViewProps> = ({
  isActive = true,
  initialPath,
  onInitialPathConsumed,
  onNotify,
}) => {
  const { t } = useI18n();
  const [tabs, setTabs] = useState<InfoTabMeta[]>(() => [createEmptyInfoTab()]);
  const [activeTabId, setActiveTabId] = useState<string>("");
  const [isDraggingOver, setIsDraggingOver] = useState(false);

  const tabsRef = useRef<InfoTabMeta[]>(tabs);
  tabsRef.current = tabs;
  const effectiveActiveTab = tabs.find((item) => item.id === activeTabId) ?? tabs[0];
  const activeTabIdRef = useRef<string>(effectiveActiveTab.id);
  activeTabIdRef.current = effectiveActiveTab.id;
  const isActiveRef = useRef(isActive);
  isActiveRef.current = isActive;
  const claimedRequestsRef = useRef<Map<string, string>>(new Map());

  const claimRequestId = useCallback((tabId: string, requestId: string): boolean => {
    const map = claimedRequestsRef.current;
    const existingOwner = map.get(requestId);
    if (existingOwner) {
      return existingOwner === tabId;
    }
    for (const owner of map.values()) {
      if (owner === tabId) {
        return false;
      }
    }
    map.set(requestId, tabId);
    return true;
  }, []);

  const releaseRequestId = useCallback((tabId: string, requestId: string) => {
    const map = claimedRequestsRef.current;
    if (map.get(requestId) === tabId) {
      map.delete(requestId);
    }
  }, []);

  const hasOtherRunningHdrStats = useCallback((tabId: string): boolean => {
    return tabsRef.current.some(
      (item) =>
        item.id !== tabId &&
        item.busy &&
        item.activeOp === "inspect_dynamic_hdr_stats"
    );
  }, []);

  const handleTabMetaChange = useCallback(
    (
      tabId: string,
      meta: Pick<InfoTabMeta, "targetPath" | "graphPath" | "hasGraph" | "busy" | "activeOp">
    ) => {
      setTabs((prev) => {
        const idx = prev.findIndex((item) => item.id === tabId);
        if (idx < 0) return prev;
        const cur = prev[idx];
        if (
          cur.targetPath === meta.targetPath &&
          cur.graphPath === meta.graphPath &&
          cur.hasGraph === meta.hasGraph &&
          cur.busy === meta.busy &&
          cur.activeOp === meta.activeOp
        ) {
          return prev;
        }
        const next = prev.slice();
        next[idx] = { ...cur, ...meta };
        tabsRef.current = next;
        return next;
      });
    },
    []
  );

  const handlePendingInspectConsumed = useCallback((tabId: string, nonce: string) => {
    setTabs((prev) => {
      const idx = prev.findIndex((item) => item.id === tabId);
      if (idx < 0) return prev;
      const cur = prev[idx];
      if (!cur.pendingInspect || cur.pendingInspect.nonce !== nonce) return prev;
      const next = prev.slice();
      next[idx] = { ...cur, pendingInspect: null };
      tabsRef.current = next;
      return next;
    });
  }, []);

  const handleNewTab = useCallback(() => {
    const fresh = createEmptyInfoTab();
    const next = [...tabsRef.current, fresh];
    tabsRef.current = next;
    setTabs(next);
    setActiveTabId(fresh.id);
  }, []);

  const handleCloseTab = useCallback((id: string) => {
    const current = tabsRef.current;
    const idx = current.findIndex((item) => item.id === id);
    if (idx < 0) return;

    if (current.length <= 1) {
      const fresh = createEmptyInfoTab();
      tabsRef.current = [fresh];
      setTabs([fresh]);
      setActiveTabId(fresh.id);
      return;
    }

    const next = current.filter((item) => item.id !== id);
    tabsRef.current = next;
    setTabs(next);
    if (activeTabIdRef.current === id) {
      const fallback = next[Math.max(0, idx - 1)] ?? next[0];
      setActiveTabId(fallback.id);
    }
  }, []);

  const infoTabTitle = (item: InfoTabMeta): string => {
    const displayPath = (item.graphPath ?? item.targetPath).trim();
    return displayPath ? basename(displayPath) : t("info.noFileTab");
  };

  useEffect(() => {
    if (!initialPath || !initialPath.trim()) return;
    const normalized = initialPath.trim().toLowerCase();
    const current = tabsRef.current;

    const existing = current.find(
      (item) => (item.graphPath ?? item.targetPath).trim().toLowerCase() === normalized
    );
    if (existing) {
      setActiveTabId(existing.id);
      if (!existing.hasGraph && !existing.busy) {
        const next = current.map((item) =>
          item.id === existing.id
            ? {
                ...item,
                targetPath: initialPath,
                pendingInspect: { path: initialPath, nonce: makeUid("insp") },
              }
            : item
        );
        tabsRef.current = next;
        setTabs(next);
      }
      onInitialPathConsumed?.();
      return;
    }

    const active = current.find((item) => item.id === activeTabIdRef.current) ?? current[0];
    if (active && !active.targetPath.trim() && !active.hasGraph && !active.busy) {
      const next = current.map((item) =>
        item.id === active.id
          ? {
              ...item,
              targetPath: initialPath,
              pendingInspect: { path: initialPath, nonce: makeUid("insp") },
            }
          : item
      );
      tabsRef.current = next;
      setTabs(next);
      setActiveTabId(active.id);
    } else {
      const fresh = createEmptyInfoTab(initialPath);
      const next = [...current, fresh];
      tabsRef.current = next;
      setTabs(next);
      setActiveTabId(fresh.id);
    }

    onInitialPathConsumed?.();
  }, [initialPath, onInitialPathConsumed]);

  useEffect(() => {
    if (!isActive) {
      setIsDraggingOver(false);
      return;
    }
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    getCurrentWebview()
      .onDragDropEvent((event) => {
        if (!isActiveRef.current) return;
        if (event.payload.type === "enter" || event.payload.type === "over") {
          setIsDraggingOver(true);
        } else if (event.payload.type === "leave") {
          setIsDraggingOver(false);
        } else if (event.payload.type === "drop") {
          setIsDraggingOver(false);
          const rawPaths = event.payload.paths ?? [];
          const seen = new Set<string>();
          const uniquePaths: string[] = [];
          for (const p of rawPaths) {
            const trimmed = p.trim();
            if (!trimmed) continue;
            const key = trimmed.toLowerCase();
            if (seen.has(key)) continue;
            seen.add(key);
            uniquePaths.push(trimmed);
          }
          if (uniquePaths.length === 0) return;

          const current = tabsRef.current;
          const active =
            current.find((item) => item.id === activeTabIdRef.current) ?? current[0];
          const isActiveEmpty =
            Boolean(active) &&
            !active.targetPath.trim() &&
            !active.hasGraph &&
            !active.busy;

          if (uniquePaths.length === 1) {
            const filePath = uniquePaths[0];
            if (active && !active.busy) {
              const next = current.map((item) =>
                item.id === active.id
                  ? {
                      ...item,
                      targetPath: filePath,
                      pendingInspect: { path: filePath, nonce: makeUid("insp") },
                    }
                  : item
              );
              tabsRef.current = next;
              setTabs(next);
              setActiveTabId(active.id);
            } else {
              const fresh = createEmptyInfoTab(filePath);
              const next = [...current, fresh];
              tabsRef.current = next;
              setTabs(next);
              setActiveTabId(fresh.id);
            }
          } else if (isActiveEmpty && active) {
            const newTabs = uniquePaths.slice(1).map((p) => createEmptyInfoTab(p));
            const next = [
              ...current.map((item) =>
                item.id === active.id
                  ? {
                      ...item,
                      targetPath: uniquePaths[0],
                      pendingInspect: { path: uniquePaths[0], nonce: makeUid("insp") },
                    }
                  : item
              ),
              ...newTabs,
            ];
            tabsRef.current = next;
            setTabs(next);
            setActiveTabId(active.id);
          } else {
            const newTabs = uniquePaths.map((p) => createEmptyInfoTab(p));
            const next = [...current, ...newTabs];
            tabsRef.current = next;
            setTabs(next);
            setActiveTabId(newTabs[0].id);
          }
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

  return (
    <div className="info-outer">
      <div className="job-tabs-bar">
        {tabs.map((item) => {
          const title = infoTabTitle(item);
          const fullTooltip = (item.graphPath ?? item.targetPath).trim() || title;
          return (
            <div
              key={item.id}
              className={`job-tab ${item.id === effectiveActiveTab.id ? "active" : ""}`}
              onClick={() => setActiveTabId(item.id)}
              onAuxClick={(e) => {
                if (e.button === 1) {
                  e.preventDefault();
                  handleCloseTab(item.id);
                }
              }}
              title={fullTooltip}
            >
              {item.busy ? (
                <Loader2 size={13} className="icon-spin" />
              ) : (
                <FileSearch size={13} />
              )}
              <span className="job-tab-title">{title}</span>
              <button
                type="button"
                className="job-tab-close"
                title={t("info.closeTab")}
                onClick={(e) => {
                  e.stopPropagation();
                  handleCloseTab(item.id);
                }}
              >
                <X size={12} />
              </button>
            </div>
          );
        })}
        <button
          type="button"
          className="job-tab-add"
          onClick={handleNewTab}
          title={t("info.newTab")}
        >
          <Plus size={15} />
        </button>
      </div>

      {tabs.map((item) => (
        <InfoTabPane
          key={item.id}
          tabId={item.id}
          isVisible={item.id === effectiveActiveTab.id}
          pendingInspect={item.pendingInspect}
          onPendingInspectConsumed={handlePendingInspectConsumed}
          onMetaChange={handleTabMetaChange}
          claimRequestId={claimRequestId}
          releaseRequestId={releaseRequestId}
          hasOtherRunningHdrStats={hasOtherRunningHdrStats}
          onNotify={onNotify}
        />
      ))}

      {isDraggingOver && (
        <div className="drop-overlay">
          <Upload size={38} color="#4c9be8" />
          <div className="drop-overlay-title">{t("info.dropOverlayTitle")}</div>
          <div style={{ color: "var(--text-secondary)" }}>{t("info.dropOverlaySub")}</div>
        </div>
      )}
    </div>
  );
};
