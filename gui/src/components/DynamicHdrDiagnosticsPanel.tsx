import React, { useEffect, useMemo, useState } from "react";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  AlertTriangle,
  BarChart3,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Download,
  Loader2,
  Sliders,
} from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type {
  AnalysisProgressEvent,
  DynamicHdrPlotKind,
  DynamicHdrStats,
  L1PlotPoint,
  RpuEditResult,
  RpuStudioEditSpec,
  TrimPlotPoint,
} from "../types/ipc";
import {
  basename,
  dirname,
  extractErrorMessage,
  formatBytes,
  formatEta,
} from "../utils/format";

interface DynamicHdrDiagnosticsPanelProps {
  filePath: string;
  stats: DynamicHdrStats;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

type ChartTab = "l1" | "l2" | "l8" | "hdr10plus";
type TrimChannel =
  | "lift"
  | "gain"
  | "gamma"
  | "saturation"
  | "chroma_weight"
  | "ms_weight"
  | "mid_contrast"
  | "clip_trim";

const TRIM_COLORS: Record<TrimChannel, string> = {
  lift: "#4c9be8",
  gain: "#4caf6e",
  gamma: "#e2a43b",
  saturation: "#9e75e8",
  chroma_weight: "#38b2ac",
  ms_weight: "#f08c8c",
  mid_contrast: "#cbd5e1",
  clip_trim: "#f472b6",
};

const TRIM_LABELS: Record<TrimChannel, string> = {
  lift: "Offset/Lift",
  gain: "Slope/Gain",
  gamma: "Power/Gamma",
  saturation: "Saturation",
  chroma_weight: "Chroma",
  ms_weight: "MS Weight",
  mid_contrast: "Mid Contrast",
  clip_trim: "Clip Trim",
};

const SVG_W = 760;
const SVG_H = 220;
const PAD_L = 52;
const PAD_R = 16;
const PAD_T = 16;
const PAD_B = 28;
const PLOT_W = SVG_W - PAD_L - PAD_R;
const PLOT_H = SVG_H - PAD_T - PAD_B;

function buildPolyline(
  count: number,
  getValue: (i: number) => number,
  yMin: number,
  yMax: number
): string {
  if (count === 0) return "";
  const span = Math.max(1e-6, yMax - yMin);
  return Array.from({ length: count }, (_, i) => {
    const x = PAD_L + (count === 1 ? PLOT_W / 2 : (i / (count - 1)) * PLOT_W);
    const val = getValue(i);
    const y = PAD_T + PLOT_H - ((val - yMin) / span) * PLOT_H;
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  }).join(" ");
}

function formatSec(sec: number | null | undefined): string {
  if (sec == null || !Number.isFinite(sec)) return "-";
  const total = Math.max(0, Math.floor(sec));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return h > 0
    ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`
    : `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

export const DynamicHdrDiagnosticsPanel: React.FC<DynamicHdrDiagnosticsPanelProps> = ({
  filePath,
  stats,
  onNotify,
}) => {
  const { t } = useI18n();
  const dv = stats.dovi_rpu;
  const h10p = stats.hdr10_plus;

  const availableTabs = useMemo<ChartTab[]>(() => {
    const tabs: ChartTab[] = [];
    if (dv && dv.l1_plot.length > 0) tabs.push("l1");
    if (dv && dv.l2_targets_nits.length > 0) tabs.push("l2");
    if (dv && dv.l8_targets_nits.length > 0) tabs.push("l8");
    if (h10p && h10p.plot.length > 0) tabs.push("hdr10plus");
    return tabs;
  }, [dv, h10p]);

  const [activeTab, setActiveTab] = useState<ChartTab>(() => availableTabs[0] ?? "l1");
  const [l1Unit, setL1Unit] = useState<"nits" | "pq">("nits");
  const [l2Target, setL2Target] = useState<number>(() => dv?.l2_targets_nits[0] ?? 100);
  const [l8Target, setL8Target] = useState<number>(() => dv?.l8_targets_nits[0] ?? 100);
  const [enabledTrims, setEnabledTrims] = useState<Set<TrimChannel>>(
    () => new Set(["lift", "gain", "gamma", "saturation"])
  );
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);
  const [panelOpen, setPanelOpen] = useState(true);
  const [exporting, setExporting] = useState(false);
  const [opProgress, setOpProgress] = useState<AnalysisProgressEvent | null>(null);

  // RPU Metadata Studio state
  const [studioOpen, setStudioOpen] = useState(false);
  const [studioBusy, setStudioBusy] = useState(false);

  useEffect(() => {
    if (!exporting && !studioBusy) {
      setOpProgress(null);
      return;
    }
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    ipcApi
      .onAnalysisProgress((ev) => {
        if (
          ev.operation === "export_dynamic_hdr_plot" ||
          ev.operation === "edit_rpu_metadata"
        ) {
          setOpProgress(ev);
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
  }, [exporting, studioBusy]);
  const [editMode, setEditMode] = useState<string>("");
  const [removeCmv4, setRemoveCmv4] = useState(false);
  const [removeMapping, setRemoveMapping] = useState(false);
  const [cropL5, setCropL5] = useState(false);
  const [dropL5, setDropL5] = useState(false);
  const [addCmv4Default, setAddCmv4Default] = useState(false);
  const [overrideL6, setOverrideL6] = useState(false);
  const [l6MaxDml, setL6MaxDml] = useState(() => dv?.l6_entries[0]?.max_display_mastering_luminance ?? 1000);
  const [l6MinDml, setL6MinDml] = useState(() => dv?.l6_entries[0]?.min_display_mastering_luminance ?? 1);
  const [l6MaxCll, setL6MaxCll] = useState(() => dv?.l6_entries[0]?.max_content_light_level ?? 1000);
  const [l6MaxFall, setL6MaxFall] = useState(() => dv?.l6_entries[0]?.max_frame_average_light_level ?? 250);
  const [l9Primaries, setL9Primaries] = useState("");
  const [l11ContentType, setL11ContentType] = useState("");
  const [srcRpuPath, setSrcRpuPath] = useState("");
  const [copyLevels, setCopyLevels] = useState<Set<number>>(() => new Set([1, 2, 5]));
  const [allowCmv4Transfer, setAllowCmv4Transfer] = useState(false);
  const [editResult, setEditResult] = useState<RpuEditResult | null>(null);

  const effectiveTab: ChartTab = availableTabs.includes(activeTab)
    ? activeTab
    : (availableTabs[0] ?? "l1");

  const activeL2Points = useMemo<TrimPlotPoint[]>(() => {
    if (!dv) return [];
    const target = dv.l2_targets_nits.includes(l2Target) ? l2Target : dv.l2_targets_nits[0];
    return dv.l2_plot.filter((p) => p.target_nits === target);
  }, [dv, l2Target]);

  const activeL8Points = useMemo<TrimPlotPoint[]>(() => {
    if (!dv) return [];
    const target = dv.l8_targets_nits.includes(l8Target) ? l8Target : dv.l8_targets_nits[0];
    return dv.l8_plot.filter((p) => p.target_nits === target);
  }, [dv, l8Target]);

  const toggleTrimChannel = (ch: TrimChannel) => {
    setEnabledTrims((prev) => {
      const next = new Set(prev);
      if (next.has(ch)) next.delete(ch);
      else next.add(ch);
      return next;
    });
  };

  const toggleCopyLevel = (lvl: number) => {
    setCopyLevels((prev) => {
      const next = new Set(prev);
      if (next.has(lvl)) next.delete(lvl);
      else next.add(lvl);
      return next;
    });
  };

  const handleExportPng = async () => {
    const plotKind: DynamicHdrPlotKind =
      effectiveTab === "l1"
        ? "dovi_l1"
        : effectiveTab === "l2"
          ? "dovi_l2"
          : effectiveTab === "l8"
            ? "dovi_l8"
            : "hdr10_plus";
    const stem = basename(filePath).replace(/\.[^.]+$/, "") || "hdr_plot";
    const dir = dirname(filePath);
    const defaultName = `${stem}_${plotKind}.png`;
    const outPath = await save({
      title: t("hdr.exportPngTitle"),
      defaultPath: dir ? `${dir}\\${defaultName}` : defaultName,
      filters: [{ name: "PNG Image", extensions: ["png"] }],
    });
    if (!outPath) return;

    setExporting(true);
    try {
      const targetNits =
        effectiveTab === "l2" ? l2Target : effectiveTab === "l8" ? l8Target : null;
      const res = await ipcApi.exportDynamicHdrPlot({
        input_path: filePath,
        output_path: outPath,
        plot_kind: plotKind,
        target_nits: targetNits,
      });
      onNotify(
        "success",
        t("hdr.exportPngSuccess", {
          path: res.output_path,
          size: formatBytes(res.file_size_bytes),
        })
      );
      if (res.warnings.length > 0) {
        onNotify("info", res.warnings.join(" | "));
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setExporting(false);
    }
  };

  const handlePickSourceRpu = async () => {
    const picked = await open({
      multiple: false,
      title: t("hdr.studio.pickSourceRpu"),
      filters: [{ name: "Dolby Vision RPU", extensions: ["bin", "rpu"] }],
    });
    if (typeof picked === "string" && picked) {
      setSrcRpuPath(picked);
    }
  };

  const handleApplyRpuEdit = async () => {
    const stem = basename(filePath).replace(/\.[^.]+$/, "") || "movie";
    const dir = dirname(filePath);
    const defaultName = `${stem}_edited_RPU.bin`;
    const outPath = await save({
      title: t("hdr.studio.saveOutputTitle"),
      defaultPath: dir ? `${dir}\\${defaultName}` : defaultName,
      filters: [{ name: "Dolby Vision RPU", extensions: ["bin"] }],
    });
    if (!outPath) return;

    const spec: RpuStudioEditSpec = {
      input_path: filePath,
      output_path: outPath,
      mode: editMode === "" ? null : Number.parseInt(editMode, 10),
      remove_cmv4: removeCmv4,
      remove_mapping: removeMapping,
      crop_l5: cropL5,
      drop_l5: dropL5,
      source_rpu_for_levels: srcRpuPath.trim() ? srcRpuPath.trim() : null,
      copy_rpu_levels: srcRpuPath.trim() ? Array.from(copyLevels).sort((a, b) => a - b) : [],
      allow_cmv4_transfer: allowCmv4Transfer,
      add_cmv4_default_metadata: addCmv4Default,
      l6: overrideL6
        ? {
            max_display_mastering_luminance: Math.max(1, l6MaxDml),
            min_display_mastering_luminance: Math.max(0, l6MinDml),
            max_content_light_level: Math.max(0, l6MaxCll),
            max_frame_average_light_level: Math.max(0, l6MaxFall),
          }
        : null,
      l9_primaries: l9Primaries ? l9Primaries : null,
      l11_content_type: l11ContentType === "" ? null : Number.parseInt(l11ContentType, 10),
    };

    setStudioBusy(true);
    try {
      const res = await ipcApi.editRpuMetadata(spec);
      setEditResult(res);
      onNotify(
        "success",
        t("hdr.studio.applySuccess", {
          path: res.output_path,
          size: formatBytes(res.output_size_bytes),
        })
      );
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setStudioBusy(false);
    }
  };

  const renderSvgChart = () => {
    if (effectiveTab === "l1" && dv) {
      const pts: L1PlotPoint[] = dv.l1_plot;
      const yMin = 0;
      const maxVal =
        l1Unit === "nits"
          ? Math.max(100, ...pts.map((p) => p.max_nits))
          : Math.max(2048, ...pts.map((p) => p.max_pq));
      const yMax = l1Unit === "nits" ? Math.ceil(maxVal * 1.08) : 4095;
      const unitLabel = l1Unit === "nits" ? "nits" : "PQ";
      const curIdx = hoverIdx != null && hoverIdx < pts.length ? hoverIdx : null;
      const cur = curIdx != null ? pts[curIdx] : null;
      const hoverX =
        curIdx != null
          ? PAD_L + (pts.length === 1 ? PLOT_W / 2 : (curIdx / (pts.length - 1)) * PLOT_W)
          : 0;

      return (
        <div
          className="hdr-svg-wrap"
          onMouseLeave={() => setHoverIdx(null)}
          onMouseMove={(e) => {
            const rect = e.currentTarget.getBoundingClientRect();
            const relX = ((e.clientX - rect.left) / rect.width) * SVG_W;
            const norm = Math.max(0, Math.min(1, (relX - PAD_L) / PLOT_W));
            setHoverIdx(Math.round(norm * Math.max(0, pts.length - 1)));
          }}
        >
          <svg viewBox={`0 0 ${SVG_W} ${SVG_H}`} className="hdr-svg">
            {[0, 0.25, 0.5, 0.75, 1].map((tFrac) => {
              const y = PAD_T + PLOT_H * (1 - tFrac);
              const val = yMin + (yMax - yMin) * tFrac;
              return (
                <g key={tFrac}>
                  <line
                    x1={PAD_L}
                    x2={SVG_W - PAD_R}
                    y1={y}
                    y2={y}
                    stroke="var(--border-subtle)"
                    strokeDasharray="3 3"
                    strokeWidth={0.8}
                  />
                  <text
                    x={PAD_L - 6}
                    y={y + 3}
                    textAnchor="end"
                    fontSize={10}
                    fill="var(--text-muted)"
                  >
                    {val >= 100 ? Math.round(val) : val.toFixed(1)}
                  </text>
                </g>
              );
            })}
            {pts.map((p, i) =>
              p.is_scene_cut && pts.length <= 400 ? (
                <line
                  key={`sc-${i}`}
                  x1={PAD_L + (pts.length === 1 ? PLOT_W / 2 : (i / (pts.length - 1)) * PLOT_W)}
                  x2={PAD_L + (pts.length === 1 ? PLOT_W / 2 : (i / (pts.length - 1)) * PLOT_W)}
                  y1={PAD_T}
                  y2={PAD_T + PLOT_H}
                  stroke="var(--accent-amber)"
                  strokeOpacity={0.22}
                  strokeWidth={0.8}
                />
              ) : null
            )}
            <polyline
              fill="none"
              stroke="var(--accent-red)"
              strokeWidth={1.6}
              points={buildPolyline(
                pts.length,
                (i) => (l1Unit === "nits" ? pts[i].max_nits : pts[i].max_pq),
                yMin,
                yMax
              )}
            />
            <polyline
              fill="none"
              stroke="var(--accent-blue)"
              strokeWidth={1.4}
              points={buildPolyline(
                pts.length,
                (i) => (l1Unit === "nits" ? pts[i].avg_nits : pts[i].avg_pq),
                yMin,
                yMax
              )}
            />
            <polyline
              fill="none"
              stroke="var(--accent-green)"
              strokeWidth={1.1}
              points={buildPolyline(
                pts.length,
                (i) => (l1Unit === "nits" ? pts[i].min_nits : pts[i].min_pq),
                yMin,
                yMax
              )}
            />
            {cur && (
              <line
                x1={hoverX}
                x2={hoverX}
                y1={PAD_T}
                y2={PAD_T + PLOT_H}
                stroke="var(--text-primary)"
                strokeOpacity={0.55}
                strokeWidth={1}
              />
            )}
            <text x={PAD_L} y={SVG_H - 8} fontSize={10} fill="var(--text-muted)">
              Frame 0 ({unitLabel})
            </text>
            <text
              x={SVG_W - PAD_R}
              y={SVG_H - 8}
              textAnchor="end"
              fontSize={10}
              fill="var(--text-muted)"
            >
              Frame {dv.total_frames}
            </text>
          </svg>
          {cur && (
            <div className="hdr-chart-tooltip mono">
              <span>
                F{cur.frame_start}–{cur.frame_end} ({formatSec(cur.timestamp_sec)})
              </span>
              <span style={{ color: "var(--accent-red)" }}>
                Max: {l1Unit === "nits" ? `${cur.max_nits.toFixed(1)} nits` : cur.max_pq}
              </span>
              <span style={{ color: "var(--accent-blue)" }}>
                Avg: {l1Unit === "nits" ? `${cur.avg_nits.toFixed(2)} nits` : cur.avg_pq}
              </span>
              <span style={{ color: "var(--accent-green)" }}>
                Min: {l1Unit === "nits" ? `${cur.min_nits.toFixed(3)} nits` : cur.min_pq}
              </span>
            </div>
          )}
        </div>
      );
    }

    if ((effectiveTab === "l2" || effectiveTab === "l8") && dv) {
      const isL8 = effectiveTab === "l8";
      const pts = isL8 ? activeL8Points : activeL2Points;
      const availableChannels: TrimChannel[] = isL8
        ? ["lift", "gain", "gamma", "saturation", "chroma_weight", "ms_weight", "mid_contrast", "clip_trim"]
        : ["lift", "gain", "gamma", "saturation", "chroma_weight", "ms_weight"];
      const activeChs = availableChannels.filter((c) => enabledTrims.has(c));
      const yMin = 0;
      const yMax = 4095;
      const curIdx = hoverIdx != null && hoverIdx < pts.length ? hoverIdx : null;
      const cur = curIdx != null ? pts[curIdx] : null;
      const hoverX =
        curIdx != null
          ? PAD_L + (pts.length === 1 ? PLOT_W / 2 : (curIdx / (pts.length - 1)) * PLOT_W)
          : 0;

      return (
        <div
          className="hdr-svg-wrap"
          onMouseLeave={() => setHoverIdx(null)}
          onMouseMove={(e) => {
            const rect = e.currentTarget.getBoundingClientRect();
            const relX = ((e.clientX - rect.left) / rect.width) * SVG_W;
            const norm = Math.max(0, Math.min(1, (relX - PAD_L) / PLOT_W));
            setHoverIdx(Math.round(norm * Math.max(0, pts.length - 1)));
          }}
        >
          <svg viewBox={`0 0 ${SVG_W} ${SVG_H}`} className="hdr-svg">
            {[0, 1024, 2048, 3072, 4095].map((val) => {
              const y = PAD_T + PLOT_H * (1 - val / 4095);
              return (
                <g key={val}>
                  <line
                    x1={PAD_L}
                    x2={SVG_W - PAD_R}
                    y1={y}
                    y2={y}
                    stroke={val === 2048 ? "var(--border-strong)" : "var(--border-subtle)"}
                    strokeDasharray={val === 2048 ? undefined : "3 3"}
                    strokeWidth={val === 2048 ? 1.1 : 0.8}
                  />
                  <text
                    x={PAD_L - 6}
                    y={y + 3}
                    textAnchor="end"
                    fontSize={10}
                    fill="var(--text-muted)"
                  >
                    {val}
                  </text>
                </g>
              );
            })}
            {activeChs.map((ch) => (
              <polyline
                key={ch}
                fill="none"
                stroke={TRIM_COLORS[ch]}
                strokeWidth={1.4}
                points={buildPolyline(
                  pts.length,
                  (i) => (pts[i][ch] ?? 2048) as number,
                  yMin,
                  yMax
                )}
              />
            ))}
            {cur && (
              <line
                x1={hoverX}
                x2={hoverX}
                y1={PAD_T}
                y2={PAD_T + PLOT_H}
                stroke="var(--text-primary)"
                strokeOpacity={0.55}
                strokeWidth={1}
              />
            )}
          </svg>
          {cur && (
            <div className="hdr-chart-tooltip mono">
              <span>
                F{cur.frame_start}–{cur.frame_end} ({formatSec(cur.timestamp_sec)})
              </span>
              {activeChs.map((ch) => (
                <span key={ch} style={{ color: TRIM_COLORS[ch] }}>
                  {TRIM_LABELS[ch]}: {cur[ch] ?? "-"}
                </span>
              ))}
            </div>
          )}
        </div>
      );
    }

    if (effectiveTab === "hdr10plus" && h10p) {
      const pts = h10p.plot;
      const yMax = Math.max(100, Math.ceil(h10p.max_scl_peak_nits * 1.1));
      const curIdx = hoverIdx != null && hoverIdx < pts.length ? hoverIdx : null;
      const cur = curIdx != null ? pts[curIdx] : null;
      const hoverX =
        curIdx != null
          ? PAD_L + (pts.length === 1 ? PLOT_W / 2 : (curIdx / (pts.length - 1)) * PLOT_W)
          : 0;

      return (
        <div
          className="hdr-svg-wrap"
          onMouseLeave={() => setHoverIdx(null)}
          onMouseMove={(e) => {
            const rect = e.currentTarget.getBoundingClientRect();
            const relX = ((e.clientX - rect.left) / rect.width) * SVG_W;
            const norm = Math.max(0, Math.min(1, (relX - PAD_L) / PLOT_W));
            setHoverIdx(Math.round(norm * Math.max(0, pts.length - 1)));
          }}
        >
          <svg viewBox={`0 0 ${SVG_W} ${SVG_H}`} className="hdr-svg">
            {[0, 0.25, 0.5, 0.75, 1].map((tFrac) => {
              const y = PAD_T + PLOT_H * (1 - tFrac);
              return (
                <g key={tFrac}>
                  <line
                    x1={PAD_L}
                    x2={SVG_W - PAD_R}
                    y1={y}
                    y2={y}
                    stroke="var(--border-subtle)"
                    strokeDasharray="3 3"
                    strokeWidth={0.8}
                  />
                  <text
                    x={PAD_L - 6}
                    y={y + 3}
                    textAnchor="end"
                    fontSize={10}
                    fill="var(--text-muted)"
                  >
                    {Math.round(yMax * tFrac)}
                  </text>
                </g>
              );
            })}
            <polyline
              fill="none"
              stroke="var(--accent-cyan)"
              strokeWidth={1.6}
              points={buildPolyline(pts.length, (i) => pts[i].max_scl_nits, 0, yMax)}
            />
            <polyline
              fill="none"
              stroke="var(--accent-blue)"
              strokeWidth={1.3}
              points={buildPolyline(pts.length, (i) => pts[i].avg_nits, 0, yMax)}
            />
            {cur && (
              <line
                x1={hoverX}
                x2={hoverX}
                y1={PAD_T}
                y2={PAD_T + PLOT_H}
                stroke="var(--text-primary)"
                strokeOpacity={0.55}
                strokeWidth={1}
              />
            )}
          </svg>
          {cur && (
            <div className="hdr-chart-tooltip mono">
              <span>
                F{cur.frame_start}–{cur.frame_end} ({formatSec(cur.timestamp_sec)})
              </span>
              <span style={{ color: "var(--accent-cyan)" }}>
                MaxSCL: {cur.max_scl_nits.toFixed(1)} nits
              </span>
              <span style={{ color: "var(--accent-blue)" }}>
                Avg: {cur.avg_nits.toFixed(1)} nits
              </span>
              {cur.distribution_99_nits != null && (
                <span>p99: {cur.distribution_99_nits.toFixed(1)} nits</span>
              )}
            </div>
          )}
        </div>
      );
    }

    return null;
  };

  const verdictTone =
    dv?.fake_dv.verdict === "genuine_dynamic"
      ? "ok"
      : dv?.fake_dv.verdict === "likely_static_or_fake"
        ? "warn"
        : dv?.fake_dv.verdict === "empty_or_constant_l1"
          ? "err"
          : "info";

  return (
    <div className="panel-box hdr-diag-panel">
      <div className="panel-header">
        <button
          type="button"
          className="panel-header-toggle"
          onClick={() => setPanelOpen((prev) => !prev)}
        >
          {panelOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          <BarChart3 size={14} />
          <span>{t("hdr.panelTitle")}</span>
        </button>
        {availableTabs.length > 0 && (
          <div className="panel-header-actions">
            <button
              className="btn btn-sm"
              disabled={exporting}
              onClick={() => void handleExportPng()}
            >
              {exporting ? (
                <Loader2 size={13} className="icon-spin" />
              ) : (
                <Download size={13} />
              )}
              <span>{t("hdr.exportPng")}</span>
            </button>
          </div>
        )}
      </div>

      {panelOpen && (
      <div className="prop-section-body">
        {(exporting || studioBusy) && (
          <div className="analysis-progress-card">
            <div className="analysis-progress-top">
              <div className="analysis-progress-title">
                <Loader2 size={14} className="icon-spin" />
                <span>
                  {exporting ? t("hdr.exportPng") : t("hdr.studio.title")}
                </span>
              </div>
              <div className="analysis-progress-stats mono">
                {opProgress?.percent != null && (
                  <strong>{opProgress.percent.toFixed(1)}%</strong>
                )}
                {opProgress?.throughput_mb_s != null &&
                  opProgress.throughput_mb_s > 0 && (
                    <span>{opProgress.throughput_mb_s.toFixed(1)} MB/s</span>
                  )}
                {opProgress?.eta_seconds != null && (
                  <span>ETA {formatEta(opProgress.eta_seconds)}</span>
                )}
              </div>
            </div>
            <div className="analysis-progress-track">
              {opProgress?.percent != null ? (
                <div
                  className="analysis-progress-fill"
                  style={{
                    width: `${Math.min(100, Math.max(0, opProgress.percent))}%`,
                  }}
                />
              ) : (
                <div className="analysis-progress-fill indeterminate" />
              )}
            </div>
            <div className="analysis-progress-msg mono">
              {opProgress?.message ?? t("info.progressWorking")}
            </div>
          </div>
        )}
        {dv && (
          <>
            <div className={`alert-box ${verdictTone}`}>
              <div className="prop-inline" style={{ justifyContent: "space-between" }}>
                <div className="prop-inline">
                  {verdictTone === "ok" ? (
                    <CheckCircle2 size={14} />
                  ) : (
                    <AlertTriangle size={14} />
                  )}
                  <strong>
                    {dv.fake_dv.verdict === "genuine_dynamic"
                      ? t("hdr.verdict.genuine")
                      : dv.fake_dv.verdict === "likely_static_or_fake"
                        ? t("hdr.verdict.static")
                        : dv.fake_dv.verdict === "empty_or_constant_l1"
                          ? t("hdr.verdict.constant")
                          : t("hdr.verdict.unknown")}
                  </strong>
                </div>
                <span className="mono" style={{ fontSize: 11 }}>
                  P{dv.profile ?? "?"} {dv.el_type ? `(${dv.el_type})` : ""} · {dv.cm_version}
                </span>
              </div>
              {dv.fake_dv.reasons.length > 0 && (
                <div style={{ marginTop: 4, fontSize: 12 }}>
                  {dv.fake_dv.reasons.join(" · ")}
                </div>
              )}
            </div>

            <div className="hdr-meta-strip mono">
              <span>
                {t("hdr.meta.frames")}: {dv.total_frames}
              </span>
              <span>
                {t("hdr.meta.scenes")}: {dv.scene_count}
              </span>
              {dv.l1_summary && (
                <>
                  <span>L1 Peak: {dv.l1_summary.max_nits.toFixed(0)} nits</span>
                  <span>L1 p99: {dv.l1_summary.peak_99_nits.toFixed(0)} nits</span>
                  <span>L1 Avg: {dv.l1_summary.avg_nits.toFixed(1)} nits</span>
                </>
              )}
              {dv.l5_summary && (
                <span>
                  L5: T{dv.l5_summary.top} B{dv.l5_summary.bottom} L{dv.l5_summary.left} R
                  {dv.l5_summary.right}
                  {dv.l5_summary.has_variable_crops ? " (var)" : ""}
                </span>
              )}
              {dv.l6_entries[0] && (
                <span>
                  L6: {dv.l6_entries[0].max_display_mastering_luminance}/
                  {dv.l6_entries[0].min_display_mastering_luminance} nits · CLL{" "}
                  {dv.l6_entries[0].max_content_light_level} / FALL{" "}
                  {dv.l6_entries[0].max_frame_average_light_level}
                </span>
              )}
              {dv.l9_primaries.length > 0 && <span>L9: {dv.l9_primaries.join(", ")}</span>}
              {dv.l11_content_types.length > 0 && (
                <span>L11: {dv.l11_content_types.join(", ")}</span>
              )}
            </div>
          </>
        )}

        {h10p && !dv && (
          <div className={`alert-box ${h10p.is_likely_static ? "warn" : "ok"}`}>
            <strong>
              HDR10+ · {h10p.total_frames} frames · {h10p.scene_count} scenes · Peak{" "}
              {h10p.max_scl_peak_nits.toFixed(0)} nits · Avg {h10p.avg_nits.toFixed(1)} nits
            </strong>
          </div>
        )}

        {availableTabs.length > 0 && (
          <div>
            <div className="hdr-chart-tabs">
              {availableTabs.map((tab) => (
                <button
                  key={tab}
                  className={`btn btn-sm ${effectiveTab === tab ? "btn-primary" : ""}`}
                  onClick={() => {
                    setActiveTab(tab);
                    setHoverIdx(null);
                  }}
                >
                  {tab === "l1"
                    ? t("hdr.tab.l1")
                    : tab === "l2"
                      ? t("hdr.tab.l2")
                      : tab === "l8"
                        ? t("hdr.tab.l8")
                        : t("hdr.tab.hdr10plus")}
                </button>
              ))}

              <div style={{ flex: 1 }} />

              {effectiveTab === "l1" && (
                <div className="prop-inline">
                  <button
                    className={`btn btn-sm ${l1Unit === "nits" ? "btn-primary" : ""}`}
                    onClick={() => setL1Unit("nits")}
                  >
                    Nits
                  </button>
                  <button
                    className={`btn btn-sm ${l1Unit === "pq" ? "btn-primary" : ""}`}
                    onClick={() => setL1Unit("pq")}
                  >
                    PQ
                  </button>
                </div>
              )}

              {effectiveTab === "l2" && dv && dv.l2_targets_nits.length > 0 && (
                <select
                  value={l2Target}
                  onChange={(e) => setL2Target(Number.parseInt(e.target.value, 10))}
                >
                  {dv.l2_targets_nits.map((n) => (
                    <option key={n} value={n}>
                      {n} nits
                    </option>
                  ))}
                </select>
              )}

              {effectiveTab === "l8" && dv && dv.l8_targets_nits.length > 0 && (
                <select
                  value={l8Target}
                  onChange={(e) => setL8Target(Number.parseInt(e.target.value, 10))}
                >
                  {dv.l8_targets_nits.map((n) => (
                    <option key={n} value={n}>
                      {n} nits
                    </option>
                  ))}
                </select>
              )}
            </div>

            {(effectiveTab === "l2" || effectiveTab === "l8") && (
              <div className="hdr-trim-toggles">
                {(effectiveTab === "l8"
                  ? ([
                      "lift",
                      "gain",
                      "gamma",
                      "saturation",
                      "chroma_weight",
                      "ms_weight",
                      "mid_contrast",
                      "clip_trim",
                    ] as TrimChannel[])
                  : ([
                      "lift",
                      "gain",
                      "gamma",
                      "saturation",
                      "chroma_weight",
                      "ms_weight",
                    ] as TrimChannel[])
                ).map((ch) => (
                  <label key={ch} className="prop-inline" style={{ fontSize: 11 }}>
                    <input
                      type="checkbox"
                      checked={enabledTrims.has(ch)}
                      onChange={() => toggleTrimChannel(ch)}
                    />
                    <span style={{ color: TRIM_COLORS[ch], fontWeight: 600 }}>
                      {TRIM_LABELS[ch]}
                    </span>
                  </label>
                ))}
              </div>
            )}

            {renderSvgChart()}
          </div>
        )}

        {/* Collapsible RPU Metadata Studio */}
        {dv && (
          <div className="rpu-studio-box">
            <button
              className="prop-section-toggle"
              onClick={() => setStudioOpen((prev) => !prev)}
            >
              {studioOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              <Sliders size={13} />
              <span>{t("hdr.studio.title")}</span>
            </button>

            {studioOpen && (
              <div className="prop-section-body">
                <div className="prop-grid-2">
                  <div className="prop-row">
                    <label className="prop-label">{t("hdr.studio.mode")}</label>
                    <select value={editMode} onChange={(e) => setEditMode(e.target.value)}>
                      <option value="">{t("hdr.studio.modeKeep")}</option>
                      <option value="2">Convert to Profile 8.1 (mode 2)</option>
                      <option value="3">Profile 5 -&gt; 8.1 (mode 3)</option>
                    </select>
                  </div>
                  <div className="prop-row">
                    <label className="prop-label">{t("hdr.studio.l9Primaries")}</label>
                    <select value={l9Primaries} onChange={(e) => setL9Primaries(e.target.value)}>
                      <option value="">{t("hdr.studio.noChange")}</option>
                      <option value="DCIP3D65">DCI-P3 D65</option>
                      <option value="BT2020">BT.2020</option>
                      <option value="BT709">BT.709</option>
                      <option value="DCIP3">DCI-P3</option>
                    </select>
                  </div>
                </div>

                <div className="prop-grid-2">
                  <div className="prop-row">
                    <label className="prop-label">{t("hdr.studio.l11ContentType")}</label>
                    <select
                      value={l11ContentType}
                      onChange={(e) => setL11ContentType(e.target.value)}
                    >
                      <option value="">{t("hdr.studio.noChange")}</option>
                      <option value="0">0 — Unknown</option>
                      <option value="1">1 — Cinema</option>
                      <option value="2">2 — Game</option>
                      <option value="3">3 — Graphics</option>
                      <option value="4">4 — Photo</option>
                    </select>
                  </div>
                  <div className="prop-row">
                    <label className="prop-label">{t("hdr.studio.sourceRpuTransfer")}</label>
                    <div className="prop-inline">
                      <input
                        type="text"
                        className="mono"
                        style={{ flex: 1 }}
                        value={srcRpuPath}
                        placeholder="Optional source RPU.bin"
                        onChange={(e) => setSrcRpuPath(e.target.value)}
                      />
                      <button className="btn btn-sm" onClick={() => void handlePickSourceRpu()}>
                        {t("common.browse")}
                      </button>
                    </div>
                  </div>
                </div>

                {srcRpuPath.trim() && (
                  <div className="prop-inline" style={{ flexWrap: "wrap", gap: 10 }}>
                    {[1, 2, 5, 6, 8, 9, 11].map((lvl) => (
                      <label key={lvl} className="prop-inline" style={{ fontSize: 12 }}>
                        <input
                          type="checkbox"
                          checked={copyLevels.has(lvl)}
                          onChange={() => toggleCopyLevel(lvl)}
                        />
                        <span>L{lvl}</span>
                      </label>
                    ))}
                    <label className="prop-inline" style={{ fontSize: 12 }}>
                      <input
                        type="checkbox"
                        checked={allowCmv4Transfer}
                        onChange={(e) => setAllowCmv4Transfer(e.target.checked)}
                      />
                      <span>allow_cmv4_transfer</span>
                    </label>
                  </div>
                )}

                <div className="prop-inline" style={{ flexWrap: "wrap", gap: 12 }}>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={cropL5}
                      onChange={(e) => setCropL5(e.target.checked)}
                    />
                    <span>Crop L5 (0,0,0,0)</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={dropL5}
                      onChange={(e) => setDropL5(e.target.checked)}
                    />
                    <span>Drop L5</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={removeCmv4}
                      onChange={(e) => setRemoveCmv4(e.target.checked)}
                    />
                    <span>Remove CMv4.0</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={removeMapping}
                      onChange={(e) => setRemoveMapping(e.target.checked)}
                    />
                    <span>Remove Mapping</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={addCmv4Default}
                      onChange={(e) => setAddCmv4Default(e.target.checked)}
                    />
                    <span>Add CMv4.0 defaults</span>
                  </label>
                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={overrideL6}
                      onChange={(e) => setOverrideL6(e.target.checked)}
                    />
                    <span>Override L6</span>
                  </label>
                </div>

                {overrideL6 && (
                  <div className="prop-grid-4">
                    <div className="prop-row">
                      <label className="prop-label">Max DML</label>
                      <input
                        type="number"
                        min={1}
                        max={10000}
                        value={l6MaxDml}
                        onChange={(e) => setL6MaxDml(Number.parseInt(e.target.value, 10) || 1000)}
                      />
                    </div>
                    <div className="prop-row">
                      <label className="prop-label">Min DML</label>
                      <input
                        type="number"
                        min={0}
                        max={10000}
                        value={l6MinDml}
                        onChange={(e) => setL6MinDml(Number.parseInt(e.target.value, 10) || 0)}
                      />
                    </div>
                    <div className="prop-row">
                      <label className="prop-label">Max CLL</label>
                      <input
                        type="number"
                        min={0}
                        max={10000}
                        value={l6MaxCll}
                        onChange={(e) => setL6MaxCll(Number.parseInt(e.target.value, 10) || 0)}
                      />
                    </div>
                    <div className="prop-row">
                      <label className="prop-label">Max FALL</label>
                      <input
                        type="number"
                        min={0}
                        max={10000}
                        value={l6MaxFall}
                        onChange={(e) => setL6MaxFall(Number.parseInt(e.target.value, 10) || 0)}
                      />
                    </div>
                  </div>
                )}

                <div className="prop-inline" style={{ justifyContent: "flex-end" }}>
                  <button
                    className="btn btn-primary btn-sm"
                    disabled={studioBusy}
                    onClick={() => void handleApplyRpuEdit()}
                  >
                    {studioBusy ? (
                      <Loader2 size={13} className="icon-spin" />
                    ) : (
                      <Sliders size={13} />
                    )}
                    <span>{t("hdr.studio.applyButton")}</span>
                  </button>
                </div>

                {editResult && (
                  <div className="rpu-diff-grid">
                    <div className="alert-box ok" style={{ gridColumn: "1 / -1" }}>
                      <strong>{editResult.changes_applied.join(" · ")}</strong>
                    </div>
                    <div className="rpu-diff-card mono">
                      <div className="prop-label">BEFORE</div>
                      <div>
                        P{editResult.before.profile ?? "?"} · {editResult.before.cm_version}
                      </div>
                      <div>
                        {editResult.before.total_frames} frames · {editResult.before.scene_count}{" "}
                        scenes
                      </div>
                      <div>
                        L5: {editResult.before.l5_top ?? "-"}/{editResult.before.l5_bottom ?? "-"}/
                        {editResult.before.l5_left ?? "-"}/{editResult.before.l5_right ?? "-"}
                      </div>
                      <div>
                        L6: {editResult.before.l6_max_dml ?? "-"}/
                        {editResult.before.l6_min_dml ?? "-"} · CLL{" "}
                        {editResult.before.l6_max_cll ?? "-"} / FALL{" "}
                        {editResult.before.l6_max_fall ?? "-"}
                      </div>
                      <div>L9: {editResult.before.l9_primaries.join(", ") || "-"}</div>
                    </div>
                    <div className="rpu-diff-card mono">
                      <div className="prop-label">AFTER</div>
                      <div>
                        P{editResult.after.profile ?? "?"} · {editResult.after.cm_version}
                      </div>
                      <div>
                        {editResult.after.total_frames} frames · {editResult.after.scene_count}{" "}
                        scenes
                      </div>
                      <div>
                        L5: {editResult.after.l5_top ?? "-"}/{editResult.after.l5_bottom ?? "-"}/
                        {editResult.after.l5_left ?? "-"}/{editResult.after.l5_right ?? "-"}
                      </div>
                      <div>
                        L6: {editResult.after.l6_max_dml ?? "-"}/
                        {editResult.after.l6_min_dml ?? "-"} · CLL{" "}
                        {editResult.after.l6_max_cll ?? "-"} / FALL{" "}
                        {editResult.after.l6_max_fall ?? "-"}
                      </div>
                      <div>L9: {editResult.after.l9_primaries.join(", ") || "-"}</div>
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {stats.warnings.length > 0 && (
          <div className="alert-box warn">{stats.warnings.join(" | ")}</div>
        )}
      </div>
      )}
    </div>
  );
};
