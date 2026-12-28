import React, { useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { FolderOpen, Play, Search } from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type {
  BatchScanResult,
  CleanupPolicy,
  HardwareCapabilities,
  PresetInfo,
  TrackAutoNamerConfig,
} from "../types/ipc";
import {
  extractErrorMessage,
  formatBytes,
  getMaxCpuParallelism,
  getMaxGpuParallelism,
  recommendedCpuParallelism,
} from "../utils/format";

interface BatchViewProps {
  presets: PresetInfo[];
  hardware: HardwareCapabilities | null;
  cleanupPolicy: CleanupPolicy;
  scratchDir: string;
  defaultParallelCpu: number | null;
  defaultParallelGpu: number | null;
  autoNamerConfig: Required<TrackAutoNamerConfig>;
  onBatchSubmitted: () => void;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

export const BatchView: React.FC<BatchViewProps> = ({
  presets,
  hardware,
  cleanupPolicy,
  scratchDir,
  defaultParallelCpu,
  defaultParallelGpu,
  autoNamerConfig,
  onBatchSubmitted,
  onNotify,
}) => {
  const { t, localeMeta, translatePreset } = useI18n();
  const maxCpuLimit = getMaxCpuParallelism(hardware);
  const maxGpuLimit = getMaxGpuParallelism(hardware);
  const [inputDir, setInputDir] = useState("");
  const [outputDir, setOutputDir] = useState("");
  const [presetId, setPresetId] = useState(presets[0]?.id ?? "universal_mp4_dv");
  const [recursive, setRecursive] = useState(true);
  const [autoNameTracks, setAutoNameTracks] = useState(false);
  const [normalizeBcp47, setNormalizeBcp47] = useState(true);
  const [extensions, setExtensions] = useState("mkv, mp4, mov, ts, m2ts, webm");
  const [languages, setLanguages] = useState(() => localeMeta.defaultMediaLanguages);
  const languagesDirtyRef = useRef(false);
  const [maxCpu, setMaxCpu] = useState(() =>
    Math.min(maxCpuLimit, defaultParallelCpu ?? recommendedCpuParallelism(hardware))
  );
  const [maxGpu, setMaxGpu] = useState<number | null>(() =>
    defaultParallelGpu != null && maxGpuLimit > 0
      ? Math.min(maxGpuLimit, defaultParallelGpu)
      : null
  );
  const cpuDirtyRef = useRef(false);
  const gpuDirtyRef = useRef(false);
  const [scanResult, setScanResult] = useState<BatchScanResult | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!cpuDirtyRef.current) {
      setMaxCpu(
        Math.min(maxCpuLimit, defaultParallelCpu ?? recommendedCpuParallelism(hardware))
      );
    } else {
      setMaxCpu((prev) => Math.max(1, Math.min(maxCpuLimit, prev)));
    }
  }, [hardware, defaultParallelCpu, maxCpuLimit]);

  useEffect(() => {
    if (!gpuDirtyRef.current) {
      setMaxGpu(
        defaultParallelGpu != null && maxGpuLimit > 0
          ? Math.min(maxGpuLimit, defaultParallelGpu)
          : null
      );
    } else if (maxGpuLimit === 0) {
      setMaxGpu(null);
    } else {
      setMaxGpu((prev) => (prev == null ? null : Math.max(1, Math.min(maxGpuLimit, prev))));
    }
  }, [defaultParallelGpu, maxGpuLimit]);

  useEffect(() => {
    if (!languagesDirtyRef.current) {
      setLanguages(localeMeta.defaultMediaLanguages);
    }
  }, [localeMeta.defaultMediaLanguages]);

  useEffect(() => {
    if (presets.length > 0 && !presets.some((p) => p.id === presetId)) {
      setPresetId(presets[0].id);
    }
  }, [presets, presetId]);

  const pickDir = async (setter: (val: string) => void, title: string) => {
    const picked = await open({ directory: true, multiple: false, title });
    if (typeof picked === "string" && picked) setter(picked);
  };

  const parsedExts = () =>
    extensions
      .split(",")
      .map((s) => s.trim().replace(/^\./, "").toLowerCase())
      .filter(Boolean);

  const parsedLangs = () =>
    languages
      .split(",")
      .map((s) => s.trim().toLowerCase())
      .filter(Boolean);

  const handleScan = async () => {
    if (!inputDir.trim() || !outputDir.trim()) {
      onNotify("error", t("batch.missingDirsError"));
      return;
    }
    setBusy(true);
    try {
      const res = await ipcApi.scanBatch({
        input_dir: inputDir.trim(),
        output_dir: outputDir.trim(),
        preset_id: presetId,
        recursive,
        extensions: parsedExts(),
      });
      setScanResult(res);
      onNotify(
        "info",
        t("batch.foundFilesInfo", {
          count: res.items.length,
          size: formatBytes(res.total_size_bytes),
        })
      );
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setBusy(false);
    }
  };

  const handleSubmit = async () => {
    if (!inputDir.trim() || !outputDir.trim()) {
      onNotify("error", t("batch.missingDirsError"));
      return;
    }
    setBusy(true);
    try {
      const res = await ipcApi.submitBatch({
        input_dir: inputDir.trim(),
        output_dir: outputDir.trim(),
        preset_id: presetId,
        recursive,
        extensions: parsedExts(),
        preferred_languages: parsedLangs(),
        scratch_dir: scratchDir.trim() ? scratchDir.trim() : null,
        cleanup_policy: cleanupPolicy,
        enable_streaming_pipe: true,
        max_parallel_cpu: maxCpu,
        max_parallel_gpu: maxGpu,
        auto_name_tracks: autoNameTracks ? autoNamerConfig : null,
        normalize_bcp47: normalizeBcp47,
      });
      onNotify(
        "success",
        t("batch.submittedSuccess", {
          submitted: res.submitted_jobs.length,
          skipped: res.skipped_files.length,
        })
      );
      onBatchSubmitted();
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="view-page">
      <div className="panel-box">
        <div className="panel-header">
          <span>{t("batch.title")}</span>
        </div>
        <div className="prop-section-body">
          <div className="prop-grid-2">
            <div className="prop-row">
              <label className="prop-label">{t("batch.inputFolder")}</label>
              <div className="prop-inline">
                <input
                  type="text"
                  style={{ flex: 1 }}
                  value={inputDir}
                  placeholder="D:\Series\Season 01"
                  onChange={(e) => setInputDir(e.target.value)}
                />
                <button
                  className="btn btn-sm"
                  onClick={() => void pickDir(setInputDir, t("batch.selectInputDir"))}
                >
                  <FolderOpen size={13} />
                </button>
              </div>
            </div>

            <div className="prop-row">
              <label className="prop-label">{t("batch.outputFolder")}</label>
              <div className="prop-inline">
                <input
                  type="text"
                  style={{ flex: 1 }}
                  value={outputDir}
                  placeholder="D:\Output\Season 01"
                  onChange={(e) => setOutputDir(e.target.value)}
                />
                <button
                  className="btn btn-sm"
                  onClick={() => void pickDir(setOutputDir, t("batch.selectOutputDir"))}
                >
                  <FolderOpen size={13} />
                </button>
              </div>
            </div>

            <div className="prop-row">
              <label className="prop-label">{t("batch.smartPreset")}</label>
              <select value={presetId} onChange={(e) => setPresetId(e.target.value)}>
                {presets.map((raw) => {
                  const p = translatePreset(raw);
                  return (
                    <option key={p.id} value={p.id}>
                      {p.name} ({p.id})
                    </option>
                  );
                })}
              </select>
            </div>

            <div className="prop-row">
              <label className="prop-label">{t("batch.preferredLanguages")}</label>
              <input
                type="text"
                value={languages}
                onChange={(e) => {
                  languagesDirtyRef.current = true;
                  setLanguages(e.target.value);
                }}
              />
            </div>

            <div className="prop-row">
              <label className="prop-label">{t("batch.includedExtensions")}</label>
              <input
                type="text"
                value={extensions}
                onChange={(e) => setExtensions(e.target.value)}
              />
            </div>

            <div className="prop-row">
              <label className="prop-label">{t("batch.executionOptions")}</label>
              <div className="prop-inline" style={{ flexWrap: "wrap", gap: 12 }}>
                <label className="prop-inline">
                  <input
                    type="checkbox"
                    checked={recursive}
                    onChange={(e) => setRecursive(e.target.checked)}
                  />
                  <span>{t("batch.recursive")}</span>
                </label>
                <label className="prop-inline">
                  <input
                    type="checkbox"
                    checked={autoNameTracks}
                    onChange={(e) => setAutoNameTracks(e.target.checked)}
                  />
                  <span>{t("batch.autoNameTracks")}</span>
                </label>
                <label className="prop-inline">
                  <input
                    type="checkbox"
                    checked={normalizeBcp47}
                    onChange={(e) => setNormalizeBcp47(e.target.checked)}
                  />
                  <span>{t("batch.normalizeBcp47")}</span>
                </label>
                <label
                  className="prop-inline"
                  title={t("mux.maxCpuNodesHint", {
                    max: maxCpuLimit,
                    recommended: recommendedCpuParallelism(hardware),
                  })}
                >
                  <span>CPU/IO:</span>
                  <input
                    type="number"
                    min={1}
                    max={maxCpuLimit}
                    style={{ width: 55 }}
                    value={maxCpu}
                    onChange={(e) => {
                      cpuDirtyRef.current = true;
                      const parsed = Number.parseInt(e.target.value, 10);
                      setMaxCpu(
                        Number.isFinite(parsed)
                          ? Math.max(1, Math.min(maxCpuLimit, parsed))
                          : recommendedCpuParallelism(hardware)
                      );
                    }}
                  />
                </label>
                <label
                  className="prop-inline"
                  title={
                    maxGpuLimit > 0
                      ? t("mux.maxGpuNodesHint", {
                          max: maxGpuLimit,
                          recommended: Math.max(1, hardware?.recommended_max_gpu_jobs ?? 1),
                        })
                      : t("settings.parallel.noGpuDesc")
                  }
                >
                  <span>GPU:</span>
                  <input
                    type="number"
                    min={1}
                    max={Math.max(1, maxGpuLimit)}
                    disabled={maxGpuLimit === 0}
                    placeholder={maxGpuLimit === 0 ? "0" : t("common.auto")}
                    style={{ width: 58 }}
                    value={maxGpuLimit === 0 ? "" : (maxGpu ?? "")}
                    onChange={(e) => {
                      gpuDirtyRef.current = true;
                      if (e.target.value === "") {
                        setMaxGpu(null);
                      } else {
                        const parsed = Number.parseInt(e.target.value, 10) || 1;
                        setMaxGpu(Math.max(1, Math.min(maxGpuLimit, parsed)));
                      }
                    }}
                  />
                </label>
              </div>
            </div>
          </div>

          <div className="prop-inline" style={{ justifyContent: "flex-end", marginTop: 4 }}>
            <button className="btn" disabled={busy} onClick={handleScan}>
              <Search size={14} />
              <span>{t("batch.scanPreview")}</span>
            </button>
            <button className="btn btn-primary" disabled={busy} onClick={handleSubmit}>
              <Play size={14} />
              <span>{t("batch.startBatch")}</span>
            </button>
          </div>
        </div>
      </div>

      <div className="panel-box" style={{ flex: 1 }}>
        <div className="panel-header">
          <span>
            {t("batch.detectedFilesTitle")}{" "}
            {scanResult
              ? t("batch.detectedFilesSummary", {
                  count: scanResult.items.length,
                  size: formatBytes(scanResult.total_size_bytes),
                })
              : ""}
          </span>
        </div>
        <div className="table-scroll">
          {!scanResult ? (
            <div className="empty-drop-hint">{t("batch.emptyHint")}</div>
          ) : scanResult.items.length === 0 ? (
            <div className="empty-drop-hint">{t("batch.noMatchingFiles")}</div>
          ) : (
            <table className="data-table">
              <thead>
                <tr>
                  <th>#</th>
                  <th>{t("batch.col.relativePath")}</th>
                  <th>{t("batch.col.size")}</th>
                  <th>{t("batch.col.suggestedOutput")}</th>
                </tr>
              </thead>
              <tbody>
                {scanResult.items.map((item, idx) => (
                  <tr key={item.input_path}>
                    <td className="mono">{idx + 1}</td>
                    <td className="mono">{item.relative_path}</td>
                    <td className="mono">{formatBytes(item.file_size_bytes)}</td>
                    <td className="mono">{item.suggested_output_path}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
    </div>
  );
};
