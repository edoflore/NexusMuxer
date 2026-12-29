import React, { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Check,
  Cpu,
  Download,
  FolderOpen,
  Globe,
  Loader2,
  Monitor,
  Moon,
  Palette,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  Sparkles,
  Sun,
  Trash2,
  WifiOff,
  X,
} from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { LOCALE_METAS, useI18n, type Locale } from "../i18n";
import { useTheme } from "../theme";
import type {
  CleanupPolicy,
  HardwareCapabilities,
  OcrAddonProgressEvent,
  ThemePreference,
  UpdateReleaseInfo,
  VisionLlmAddonStatus,
} from "../types/ipc";
import {
  extractErrorMessage,
  formatBytes,
  getMaxCpuParallelism,
  getMaxGpuParallelism,
  recommendedCpuParallelism,
} from "../utils/format";

interface SettingsViewProps {
  currentVersion: string;
  hardware: HardwareCapabilities | null;
  autoCheckUpdates: boolean;
  cleanupPolicy: CleanupPolicy;
  scratchDir: string;
  defaultParallelCpu: number | null;
  defaultParallelGpu: number | null;
  skippedUpdateVersion: string | null;
  checkingUpdates: boolean;
  availableUpdate: UpdateReleaseInfo | null;
  lastUpdateStatus: string | null;
  onToggleAutoCheckUpdates: (enabled: boolean) => Promise<void>;
  onChangeCleanupPolicy: (policy: CleanupPolicy) => Promise<void>;
  onChangeScratchDir: (dir: string) => Promise<void>;
  onChangeDefaultParallelCpu: (val: number | null) => Promise<void>;
  onChangeDefaultParallelGpu: (val: number | null) => Promise<void>;
  onClearSkippedVersion: () => Promise<void>;
  onManualCheckUpdates: () => Promise<void>;
  onOpenUpdateModal: () => void;
  visionLlmStatus: VisionLlmAddonStatus | null;
  visionLlmInstalling: boolean;
  visionLlmProgress: OcrAddonProgressEvent | null;
  onInstallVisionLlm: () => Promise<void>;
  onCancelVisionLlmInstall: () => Promise<void>;
  onUninstallVisionLlm: () => Promise<void>;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

export const SettingsView: React.FC<SettingsViewProps> = ({
  currentVersion,
  hardware,
  autoCheckUpdates,
  cleanupPolicy,
  scratchDir,
  defaultParallelCpu,
  defaultParallelGpu,
  skippedUpdateVersion,
  checkingUpdates,
  availableUpdate,
  lastUpdateStatus,
  onToggleAutoCheckUpdates,
  onChangeCleanupPolicy,
  onChangeScratchDir,
  onChangeDefaultParallelCpu,
  onChangeDefaultParallelGpu,
  onClearSkippedVersion,
  onManualCheckUpdates,
  onOpenUpdateModal,
  visionLlmStatus,
  visionLlmInstalling,
  visionLlmProgress,
  onInstallVisionLlm,
  onCancelVisionLlmInstall,
  onUninstallVisionLlm,
  onNotify,
}) => {
  const { locale, settingsPath, setLocale, t, tFor } = useI18n();
  const { preference: themePref, systemTheme, setTheme } = useTheme();
  const [saving, setSaving] = useState(false);
  const [scratchDraft, setScratchDraft] = useState(scratchDir);
  const [cpuDraft, setCpuDraft] = useState(
    defaultParallelCpu != null ? String(defaultParallelCpu) : ""
  );
  const [gpuDraft, setGpuDraft] = useState(
    defaultParallelGpu != null ? String(defaultParallelGpu) : ""
  );

  const maxCpu = getMaxCpuParallelism(hardware);
  const recCpu = recommendedCpuParallelism(hardware);
  const maxGpu = getMaxGpuParallelism(hardware);
  const recGpu = hardware?.recommended_max_gpu_jobs ?? 1;

  useEffect(() => {
    setScratchDraft(scratchDir);
  }, [scratchDir]);

  useEffect(() => {
    setCpuDraft(defaultParallelCpu != null ? String(defaultParallelCpu) : "");
  }, [defaultParallelCpu]);

  useEffect(() => {
    setGpuDraft(defaultParallelGpu != null ? String(defaultParallelGpu) : "");
  }, [defaultParallelGpu]);

  const commitParallelCpu = async (raw: string) => {
    const trimmed = raw.trim();
    if (!trimmed) {
      if (defaultParallelCpu !== null) {
        await onChangeDefaultParallelCpu(null);
      }
      return;
    }
    const parsed = Number.parseInt(trimmed, 10);
    if (!Number.isFinite(parsed)) {
      setCpuDraft(defaultParallelCpu != null ? String(defaultParallelCpu) : "");
      return;
    }
    const clamped = Math.max(1, Math.min(maxCpu, parsed));
    setCpuDraft(String(clamped));
    if (clamped !== defaultParallelCpu) {
      await onChangeDefaultParallelCpu(clamped);
    }
  };

  const commitParallelGpu = async (raw: string) => {
    if (maxGpu === 0) return;
    const trimmed = raw.trim();
    if (!trimmed) {
      if (defaultParallelGpu !== null) {
        await onChangeDefaultParallelGpu(null);
      }
      return;
    }
    const parsed = Number.parseInt(trimmed, 10);
    if (!Number.isFinite(parsed)) {
      setGpuDraft(defaultParallelGpu != null ? String(defaultParallelGpu) : "");
      return;
    }
    const clamped = Math.max(1, Math.min(maxGpu, parsed));
    setGpuDraft(String(clamped));
    if (clamped !== defaultParallelGpu) {
      await onChangeDefaultParallelGpu(clamped);
    }
  };

  const commitScratchDir = async (raw: string) => {
    const trimmed = raw.trim();
    if (trimmed === scratchDir.trim()) return;
    await onChangeScratchDir(trimmed);
  };

  const browseScratchDir = async () => {
    try {
      const dir = await open({
        directory: true,
        multiple: false,
        title: t("mux.selectScratchTitle"),
      });
      if (typeof dir === "string" && dir) {
        setScratchDraft(dir);
        await onChangeScratchDir(dir);
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const cleanupBadgeClass =
    cleanupPolicy === "always_delete"
      ? "badge-hdr"
      : cleanupPolicy === "delete_on_success_keep_on_error"
        ? "badge-warn"
        : "badge-info";

  const cleanupBadgeLabel =
    cleanupPolicy === "always_delete"
      ? t("mux.cleanup.alwaysDelete")
      : cleanupPolicy === "delete_on_success_keep_on_error"
        ? t("settings.temp.badgeKeepOnError")
        : t("mux.cleanup.keepAll");

  const handleSelectLanguage = async (next: Locale, nativeName: string) => {
    if (next === locale || saving) return;
    setSaving(true);
    try {
      await setLocale(next);
      onNotify("success", tFor(next, "settings.savedNotice", { language: nativeName }));
    } catch (err) {
      onNotify(
        "error",
        t("settings.saveError", {
          error: extractErrorMessage(err, t("common.unexpectedError")),
        })
      );
    } finally {
      setSaving(false);
    }
  };

  const handleSelectTheme = async (next: ThemePreference, label: string) => {
    if (next === themePref) return;
    await setTheme(next);
    onNotify("success", t("settings.themeSavedNotice", { theme: label }));
  };

  const themeOptions: Array<{
    id: ThemePreference;
    title: string;
    desc: string;
    icon: React.ReactNode;
    extraBadge?: string;
  }> = [
    {
      id: "system",
      title: t("settings.theme.system"),
      desc: t("settings.theme.systemDesc"),
      icon: <Monitor size={18} />,
      extraBadge: t("settings.theme.systemActive", {
        mode: systemTheme === "light" ? t("settings.theme.light") : t("settings.theme.dark"),
      }),
    },
    {
      id: "dark",
      title: t("settings.theme.dark"),
      desc: t("settings.theme.darkDesc"),
      icon: <Moon size={18} />,
    },
    {
      id: "light",
      title: t("settings.theme.light"),
      desc: t("settings.theme.lightDesc"),
      icon: <Sun size={18} />,
    },
  ];

  return (
    <div className="view-page settings-page">
      <div className="view-toolbar">
        <div className="prop-inline">
          <Globe size={16} />
          <strong>{t("settings.title")}</strong>
        </div>
      </div>

      <div className="panel-box">
        <div className="panel-header">
          <div className="prop-inline" style={{ gap: 6 }}>
            <Palette size={14} />
            <span>{t("settings.themeSection")}</span>
          </div>
        </div>
        <div className="prop-section-body" style={{ gap: 12 }}>
          <div style={{ color: "var(--text-secondary)", fontSize: 12 }}>
            {t("settings.themeDesc")}
          </div>

          <div className="theme-grid">
            {themeOptions.map((opt) => {
              const active = opt.id === themePref;
              return (
                <button
                  key={opt.id}
                  type="button"
                  className={`lang-card theme-card ${active ? "active" : ""}`}
                  onClick={() => void handleSelectTheme(opt.id, opt.title)}
                >
                  <div className="lang-card-header">
                    <div className="prop-inline" style={{ gap: 7 }}>
                      {opt.icon}
                      <span className="lang-card-native">{opt.title}</span>
                    </div>
                    <div className="prop-inline" style={{ gap: 4 }}>
                      {opt.extraBadge && (
                        <span className="badge badge-info">{opt.extraBadge}</span>
                      )}
                      {active && (
                        <span className="badge badge-hdr">
                          <Check size={11} style={{ marginRight: 2 }} />
                          {t("settings.activeBadge")}
                        </span>
                      )}
                    </div>
                  </div>
                  <div className="lang-card-sub">{opt.desc}</div>
                </button>
              );
            })}
          </div>
        </div>
      </div>

      <div className="panel-box">
        <div className="panel-header">
          <span>{t("settings.languageSection")}</span>
        </div>
        <div className="prop-section-body" style={{ gap: 12 }}>
          <div style={{ color: "var(--text-secondary)", fontSize: 12 }}>
            {t("settings.languageDesc")}
          </div>

          <div className="lang-grid">
            {LOCALE_METAS.map((meta) => {
              const active = meta.code === locale;
              return (
                <button
                  key={meta.code}
                  type="button"
                  disabled={saving}
                  className={`lang-card ${active ? "active" : ""}`}
                  onClick={() => void handleSelectLanguage(meta.code, meta.nativeName)}
                >
                  <div className="lang-card-header">
                    <span className="lang-card-native">{meta.nativeName}</span>
                    <div className="prop-inline" style={{ gap: 4 }}>
                      <span className="badge badge-info">{meta.code.toUpperCase()}</span>
                      {active && (
                        <span className="badge badge-hdr">
                          <Check size={11} style={{ marginRight: 2 }} />
                          {t("settings.activeBadge")}
                        </span>
                      )}
                    </div>
                  </div>
                  <div className="lang-card-sub">{meta.englishName}</div>
                </button>
              );
            })}
          </div>

          {settingsPath && (
            <div style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
              {t("settings.configFileLabel")}{" "}
              <span className="mono" style={{ color: "var(--text-secondary)" }}>
                {settingsPath}
              </span>
            </div>
          )}
        </div>
      </div>

      <div className="panel-box">
        <div className="panel-header">
          <div className="prop-inline" style={{ gap: 6 }}>
            <Trash2 size={14} />
            <span>{t("settings.tempSection")}</span>
          </div>
          <span className={`badge ${cleanupBadgeClass}`}>{cleanupBadgeLabel}</span>
        </div>
        <div className="prop-section-body" style={{ gap: 12 }}>
          <div className="prop-row" style={{ gridTemplateColumns: "180px minmax(0, 1fr)" }}>
            <label className="prop-label" htmlFor="settings-cleanup-policy">
              {t("mux.cleanupPolicy")}
            </label>
            <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
              <select
                id="settings-cleanup-policy"
                value={cleanupPolicy}
                onChange={(e) =>
                  void onChangeCleanupPolicy(e.target.value as CleanupPolicy)
                }
              >
                <option value="always_delete">
                  {t("mux.cleanup.alwaysDelete")}
                </option>
                <option value="delete_on_success_keep_on_error">
                  {t("mux.cleanup.deleteOnSuccess")}
                </option>
                <option value="keep_all_intermediates">
                  {t("mux.cleanup.keepAll")}
                </option>
              </select>
              <span style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                {t("settings.temp.policyDesc")}
              </span>
            </div>
          </div>

          <div className="prop-row" style={{ gridTemplateColumns: "180px minmax(0, 1fr)" }}>
            <label className="prop-label" htmlFor="settings-scratch-dir">
              {t("mux.scratchDir")}
            </label>
            <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
              <div className="prop-inline" style={{ gap: 6 }}>
                <input
                  id="settings-scratch-dir"
                  type="text"
                  className="mono"
                  style={{ flex: 1 }}
                  value={scratchDraft}
                  placeholder={
                    cleanupPolicy === "always_delete"
                      ? t("mux.systemDefaultPlaceholder")
                      : t("mux.outputFolderPlaceholder")
                  }
                  onChange={(e) => setScratchDraft(e.target.value)}
                  onBlur={() => void commitScratchDir(scratchDraft)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.currentTarget.blur();
                    }
                  }}
                />
                <button
                  type="button"
                  className="btn"
                  onClick={() => void browseScratchDir()}
                >
                  <FolderOpen size={14} />
                  <span>{t("common.browse")}</span>
                </button>
                {(scratchDraft.trim() || scratchDir.trim()) && (
                  <button
                    type="button"
                    className="btn"
                    title={t("settings.temp.resetScratchTooltip")}
                    onClick={() => {
                      setScratchDraft("");
                      void onChangeScratchDir("");
                    }}
                  >
                    <RotateCcw size={13} />
                    <span>{t("mux.quickRail.reset")}</span>
                  </button>
                )}
              </div>
              <span style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                {t("settings.temp.scratchDesc")}
              </span>
            </div>
          </div>
        </div>
      </div>

      <div className="panel-box">
        <div className="panel-header">
          <div className="prop-inline" style={{ gap: 6 }}>
            <Cpu size={14} />
            <span>{t("settings.parallelSection")}</span>
          </div>
          <span className="badge badge-info">
            {maxGpu > 0
              ? t("settings.parallel.hardwareBadge", { cpu: maxCpu, gpu: maxGpu })
              : t("settings.parallel.hardwareBadgeNoGpu", { cpu: maxCpu })}
          </span>
        </div>
        <div className="prop-section-body" style={{ gap: 12 }}>
          <div className="prop-row" style={{ gridTemplateColumns: "180px minmax(0, 1fr)" }}>
            <label className="prop-label" htmlFor="settings-default-cpu">
              {t("settings.parallel.cpuLabel")}
            </label>
            <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
              <div className="prop-inline" style={{ gap: 6 }}>
                <input
                  id="settings-default-cpu"
                  type="number"
                  className="mono"
                  min={1}
                  max={maxCpu}
                  style={{ width: 120 }}
                  placeholder={t("settings.parallel.autoPlaceholder", { value: recCpu })}
                  value={cpuDraft}
                  onChange={(e) => setCpuDraft(e.target.value)}
                  onBlur={() => void commitParallelCpu(cpuDraft)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") e.currentTarget.blur();
                  }}
                />
                {(cpuDraft.trim() || defaultParallelCpu != null) && (
                  <button
                    type="button"
                    className="btn"
                    title={t("settings.parallel.resetAutoTooltip")}
                    onClick={() => {
                      setCpuDraft("");
                      void onChangeDefaultParallelCpu(null);
                    }}
                  >
                    <RotateCcw size={13} />
                    <span>{t("common.auto")}</span>
                  </button>
                )}
              </div>
              <span style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                {t("settings.parallel.cpuDesc", { max: maxCpu, recommended: recCpu })}
              </span>
            </div>
          </div>

          <div className="prop-row" style={{ gridTemplateColumns: "180px minmax(0, 1fr)" }}>
            <label className="prop-label" htmlFor="settings-default-gpu">
              {t("settings.parallel.gpuLabel")}
            </label>
            <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
              <div className="prop-inline" style={{ gap: 6 }}>
                <input
                  id="settings-default-gpu"
                  type="number"
                  className="mono"
                  min={1}
                  max={Math.max(1, maxGpu)}
                  disabled={maxGpu === 0}
                  style={{ width: 120 }}
                  placeholder={
                    maxGpu === 0
                      ? "0"
                      : t("settings.parallel.autoPlaceholder", { value: Math.max(1, recGpu) })
                  }
                  value={maxGpu === 0 ? "" : gpuDraft}
                  onChange={(e) => setGpuDraft(e.target.value)}
                  onBlur={() => void commitParallelGpu(gpuDraft)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") e.currentTarget.blur();
                  }}
                />
                {maxGpu > 0 && (gpuDraft.trim() || defaultParallelGpu != null) && (
                  <button
                    type="button"
                    className="btn"
                    title={t("settings.parallel.resetAutoTooltip")}
                    onClick={() => {
                      setGpuDraft("");
                      void onChangeDefaultParallelGpu(null);
                    }}
                  >
                    <RotateCcw size={13} />
                    <span>{t("common.auto")}</span>
                  </button>
                )}
              </div>
              <span style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                {maxGpu > 0
                  ? t("settings.parallel.gpuDesc", {
                      max: maxGpu,
                      recommended: Math.max(1, recGpu),
                    })
                  : t("settings.parallel.noGpuDesc")}
              </span>
            </div>
          </div>
        </div>
      </div>

      <div className="panel-box">
        <div className="panel-header">
          <div className="prop-inline" style={{ gap: 6 }}>
            <Sparkles size={14} />
            <span>{t("ocrAddon.sectionTitle")}</span>
          </div>
          <span
            className={`badge ${visionLlmStatus?.installed ? "badge-hdr" : "badge-info"}`}
          >
            {visionLlmStatus?.installed
              ? t("ocrAddon.badgeInstalled", {
                  size: formatBytes(visionLlmStatus.disk_bytes || visionLlmStatus.download_bytes),
                })
              : t("ocrAddon.badgeNotInstalled")}
          </span>
        </div>
        <div className="prop-section-body" style={{ gap: 10 }}>
          <div style={{ fontSize: 12, color: "var(--text-secondary)", lineHeight: 1.45 }}>
            {t("ocrAddon.desc")}
          </div>

          <div
            className="kv-info-grid"
            style={{
              padding: "8px 10px",
              borderRadius: 3,
              background: "var(--bg-surface)",
              border: "1px solid var(--border-subtle)",
            }}
          >
            <span className="prop-label">{t("ocrAddon.modelLabel")}</span>
            <span className="mono">{visionLlmStatus?.model_name ?? "GLM-OCR 0.9B (Q8_0)"}</span>
            <span className="prop-label">{t("ocrAddon.storagePathLabel")}</span>
            <span className="mono" style={{ wordBreak: "break-all" }}>
              {visionLlmStatus?.storage_dir ?? "%LOCALAPPDATA%\\NexusMuxer\\ocr-models\\vision-llm"}
            </span>
          </div>

          {visionLlmInstalling && (
            <div className="ocr-progress-wrap">
              <div className="ocr-progress-meta">
                <span>
                  {visionLlmProgress
                    ? visionLlmProgress.stage === "downloading"
                      ? t("ocrAddon.stage.downloading", { file: visionLlmProgress.current_file })
                      : visionLlmProgress.stage === "verifying"
                        ? t("ocrAddon.stage.verifying", { file: visionLlmProgress.current_file })
                        : visionLlmProgress.stage === "extracting"
                          ? t("ocrAddon.stage.extracting", { file: visionLlmProgress.current_file })
                          : visionLlmProgress.stage === "completed"
                            ? t("ocrAddon.stage.completed")
                            : t("ocrAddon.stage.cancelled")
                    : "..."}
                </span>
                <span className="mono">
                  {Math.round(visionLlmProgress?.percent ?? 0)}%
                  {visionLlmProgress?.speed_mb_s != null
                    ? ` • ${visionLlmProgress.speed_mb_s.toFixed(1)} MB/s`
                    : ""}
                </span>
              </div>
              <div className="ocr-progress-track">
                <div
                  className="ocr-progress-fill"
                  style={{ width: `${Math.round(visionLlmProgress?.percent ?? 0)}%` }}
                />
              </div>
            </div>
          )}

          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "flex-end",
              gap: 8,
              flexWrap: "wrap",
            }}
          >
            {visionLlmStatus?.installed && (
              <button
                type="button"
                className="btn"
                onClick={() => {
                  if (visionLlmStatus.storage_dir) {
                    void ipcApi
                      .openPathInExplorer(visionLlmStatus.storage_dir)
                      .catch((err) => onNotify("error", extractErrorMessage(err)));
                  }
                }}
              >
                <FolderOpen size={14} />
                <span>{t("ocrAddon.openFolder")}</span>
              </button>
            )}

            {visionLlmInstalling ? (
              <button
                type="button"
                className="btn"
                onClick={() => void onCancelVisionLlmInstall()}
              >
                <X size={14} />
                <span>{t("ocrAddon.cancelBtn")}</span>
              </button>
            ) : visionLlmStatus?.installed ? (
              <>
                <button
                  type="button"
                  className="btn"
                  onClick={() => void onInstallVisionLlm()}
                >
                  <RefreshCw size={14} />
                  <span>{t("ocrAddon.reinstallBtn")}</span>
                </button>
                <button
                  type="button"
                  className="btn btn-danger-outline"
                  onClick={() => void onUninstallVisionLlm()}
                >
                  <Trash2 size={14} />
                  <span>{t("ocrAddon.uninstallBtn")}</span>
                </button>
              </>
            ) : (
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => void onInstallVisionLlm()}
              >
                <Download size={14} />
                <span>{t("ocrAddon.installBtn")}</span>
              </button>
            )}
          </div>
        </div>
      </div>

      <div className="panel-box">
        <div className="panel-header">
          <div className="prop-inline" style={{ gap: 6 }}>
            {autoCheckUpdates ? <ShieldCheck size={14} /> : <WifiOff size={14} />}
            <span>{t("settings.updatesSection")}</span>
          </div>
          <span className={`badge ${autoCheckUpdates ? "badge-hdr" : "badge-info"}`}>
            {autoCheckUpdates
              ? t("settings.updates.badgeEnabled")
              : t("settings.updates.badgeOffline")}
          </span>
        </div>
        <div className="prop-section-body" style={{ gap: 10 }}>
          <label className="update-toggle-card">
            <input
              type="checkbox"
              checked={autoCheckUpdates}
              onChange={(e) => void onToggleAutoCheckUpdates(e.target.checked)}
            />
            <div style={{ display: "flex", flexDirection: "column", gap: 3 }}>
              <strong style={{ fontSize: 12.5 }}>
                {t("settings.updates.autoCheckLabel")}
              </strong>
              <span style={{ color: "var(--text-secondary)", fontSize: 11.5 }}>
                {t("settings.updates.autoCheckDesc")}
              </span>
            </div>
          </label>

          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 10,
              flexWrap: "wrap",
            }}
          >
            <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
              <div style={{ fontSize: 12 }}>
                {t("settings.updates.currentVersion")}{" "}
                <strong className="mono">v{currentVersion}</strong>
                {lastUpdateStatus && (
                  <span style={{ color: "var(--text-secondary)", marginLeft: 8 }}>
                    • {lastUpdateStatus}
                  </span>
                )}
              </div>
              {skippedUpdateVersion && (
                <div className="prop-inline" style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                  <span>
                    {t("settings.updates.skippedLabel", { version: skippedUpdateVersion })}
                  </span>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void onClearSkippedVersion()}
                  >
                    {t("settings.updates.clearSkipped")}
                  </button>
                </div>
              )}
            </div>

            <div className="prop-inline" style={{ gap: 6 }}>
              {availableUpdate && (
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={onOpenUpdateModal}
                >
                  <Download size={14} />
                  <span>
                    {t("menu.updateAvailablePill", { version: availableUpdate.version })}
                  </span>
                </button>
              )}
              <button
                type="button"
                className="btn"
                disabled={checkingUpdates}
                onClick={() => void onManualCheckUpdates()}
              >
                {checkingUpdates ? (
                  <Loader2 size={14} className="icon-spin" />
                ) : (
                  <RefreshCw size={14} />
                )}
                <span>
                  {checkingUpdates
                    ? t("settings.updates.checking")
                    : t("settings.updates.checkNow")}
                </span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
