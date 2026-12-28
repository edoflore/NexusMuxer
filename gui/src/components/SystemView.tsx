import React from "react";
import { RefreshCw } from "lucide-react";
import { useI18n } from "../i18n";
import { isFfmpegNvencAvailable } from "../utils/format";
import type {
  DaemonConnectionInfo,
  HardwareCapabilities,
  ToolchainStatus,
} from "../types/ipc";

interface SystemViewProps {
  daemonInfo: DaemonConnectionInfo | null;
  toolchain: ToolchainStatus | null;
  hardware: HardwareCapabilities | null;
  onRefresh: () => Promise<void>;
  onReconnect: () => Promise<void>;
}

export const SystemView: React.FC<SystemViewProps> = ({
  daemonInfo,
  toolchain,
  hardware,
  onRefresh,
  onReconnect,
}) => {
  const { t } = useI18n();
  const yesLabel = t("common.yes").toUpperCase();
  const noLabel = t("common.no").toUpperCase();

  return (
    <div className="view-page">
      <div className="view-toolbar">
        <div className="prop-inline">
          <strong>{t("system.title")}</strong>
          {toolchain && (
            <span className={`badge ${toolchain.core_ready ? "badge-hdr" : "badge-err"}`}>
              {t("system.coreStatus", {
                status: toolchain.core_ready ? t("system.coreReady") : t("system.coreIncomplete"),
              })}
            </span>
          )}
        </div>
        <div className="prop-inline">
          <button className="btn btn-sm" onClick={() => void onReconnect()}>
            {t("system.reconnectDaemon")}
          </button>
          <button className="btn btn-sm btn-primary" onClick={() => void onRefresh()}>
            <RefreshCw size={13} />
            <span>{t("system.refreshDiagnostics")}</span>
          </button>
        </div>
      </div>

      {/* Daemon & Hardware */}
      <div className="prop-grid-2">
        <div className="panel-box">
          <div className="panel-header">
            <span>{t("system.daemonPanel")}</span>
          </div>
          <div className="prop-section-body">
            <div className="kv-info-grid">
              <span className="prop-label">{t("system.connectionStatus")}</span>
              <span className="mono">
                {daemonInfo?.connected ? t("system.connected") : t("system.disconnected")}
              </span>
              <span className="prop-label">{t("system.daemonVersion")}</span>
              <span className="mono">{daemonInfo?.daemon_version ?? "-"}</span>
              <span className="prop-label">{t("system.ipcProtocol")}</span>
              <span className="mono">{daemonInfo?.protocol_version ?? "-"}</span>
              <span className="prop-label">{t("system.namedPipe")}</span>
              <span className="mono">{daemonInfo?.pipe_name ?? "\\\\.\\pipe\\nexusmuxer-ipc"}</span>
              <span className="prop-label">{t("system.spawnedByGui")}</span>
              <span>
                {daemonInfo?.spawned_by_gui ? t("system.spawnedYes") : t("system.spawnedNo")}
              </span>
              <span className="prop-label">{t("system.executable")}</span>
              <span className="mono" style={{ wordBreak: "break-all" }}>
                {daemonInfo?.daemon_exe ?? "-"}
              </span>
            </div>
          </div>
        </div>

        <div className="panel-box">
          <div className="panel-header">
            <span>{t("system.gpuPanel")}</span>
          </div>
          <div className="prop-section-body">
            {!hardware ? (
              <div style={{ color: "var(--text-muted)" }}>{t("system.hardwareNotDetected")}</div>
            ) : (
              <>
                <div className="badge-row">
                  <span className={`badge ${hardware.cuda_available ? "badge-nvidia" : "badge-info"}`}>
                    CUDA: {hardware.cuda_available ? yesLabel : noLabel}
                  </span>
                  <span className={`badge ${hardware.nvenc_available ? "badge-nvidia" : "badge-info"}`}>
                    NVENC: {hardware.nvenc_available ? yesLabel : noLabel}
                  </span>
                  <span className={`badge ${hardware.nvencc_available ? "badge-nvidia" : "badge-info"}`}>
                    NVEncC: {hardware.nvencc_available ? yesLabel : noLabel}
                  </span>
                  <span
                    className={`badge ${
                      isFfmpegNvencAvailable(hardware)
                        ? "badge-nvidia"
                        : hardware.ffmpeg_nvenc_error
                          ? "badge-warn"
                          : "badge-info"
                    }`}
                    title={hardware.ffmpeg_nvenc_error ?? undefined}
                  >
                    FFmpeg NVENC: {isFfmpegNvencAvailable(hardware) ? yesLabel : noLabel}
                  </span>
                  <span className={`badge ${hardware.qsv_available ? "badge-intel" : "badge-info"}`}>
                    QSV: {hardware.qsv_available ? yesLabel : noLabel}
                  </span>
                  <span className={`badge ${hardware.qsvencc_available ? "badge-intel" : "badge-info"}`}>
                    QSVEncC: {hardware.qsvencc_available ? yesLabel : noLabel}
                  </span>
                  <span className={`badge ${hardware.amf_available ? "badge-amd" : "badge-info"}`}>
                    AMF: {hardware.amf_available ? yesLabel : noLabel}
                  </span>
                  <span className={`badge ${hardware.vceencc_available ? "badge-amd" : "badge-info"}`}>
                    VCEEncC: {hardware.vceencc_available ? yesLabel : noLabel}
                  </span>
                  <span
                    className={`badge ${
                      hardware.ffmpeg_d3d11va_hwaccel ? "badge-hdr" : "badge-info"
                    }`}
                  >
                    D3D11VA: {hardware.ffmpeg_d3d11va_hwaccel ? yesLabel : noLabel}
                  </span>
                  <span className="badge badge-info">
                    {t("system.cpuThreadsBadge", { count: hardware.cpu_logical_cores || (navigator.hardwareConcurrency || 4) })}
                  </span>
                  <span className="badge badge-atmos">
                    {t("system.recommendedGpuJobs", { count: hardware.recommended_max_gpu_jobs })}
                  </span>
                  {(hardware.max_supported_gpu_jobs ?? 0) > 0 && (
                    <span className="badge badge-hdr">
                      {t("system.maxGpuJobsBadge", { count: hardware.max_supported_gpu_jobs ?? 0 })}
                    </span>
                  )}
                </div>

                {hardware.driver_version && (
                  <div className="mono" style={{ fontSize: 11.5 }}>
                    {t("system.nvidiaDriver", { version: hardware.driver_version })}
                  </div>
                )}
                {hardware.intel_driver_version && (
                  <div className="mono" style={{ fontSize: 11.5 }}>
                    {t("system.intelDriver", { version: hardware.intel_driver_version })}
                  </div>
                )}
                {hardware.amd_driver_version && (
                  <div className="mono" style={{ fontSize: 11.5 }}>
                    {t("system.amdDriver", { version: hardware.amd_driver_version })}
                  </div>
                )}

                {hardware.gpus.map((gpu) => {
                  const vendor = gpu.vendor ?? "nvidia";
                  const vendorClass =
                    vendor === "intel"
                      ? "badge-intel"
                      : vendor === "amd"
                        ? "badge-amd"
                        : "badge-nvidia";
                  return (
                    <div
                      key={`${vendor}-${gpu.device_id}`}
                      className="alert-box"
                      style={{ display: "flex", flexDirection: "column", gap: 4 }}
                    >
                      <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                        <span className={`badge ${vendorClass}`}>{vendor.toUpperCase()}</span>
                        <strong>
                          #{gpu.device_id} {gpu.name}
                          {gpu.vram_mb ? ` (${gpu.vram_mb} MB VRAM)` : ""}
                        </strong>
                      </div>
                      <div className="badge-row">
                        <span className="prop-label" style={{ minWidth: 50, fontSize: 10.5 }}>
                          {t("system.gpuEncodeLabel")}
                        </span>
                        <span className="badge badge-info">
                          H.264: {gpu.supports_h264 ? yesLabel : noLabel}
                        </span>
                        <span className="badge badge-info">
                          HEVC: {gpu.supports_hevc ? yesLabel : noLabel}
                        </span>
                        <span className="badge badge-info">
                          HEVC 10-bit: {gpu.supports_hevc_10bit ? yesLabel : noLabel}
                        </span>
                        <span className="badge badge-info">
                          AV1: {gpu.supports_av1 ? yesLabel : noLabel}
                        </span>
                        <span
                          className={`badge ${
                            gpu.supports_dynamic_hdr_encode ? "badge-dv" : "badge-info"
                          }`}
                        >
                          DV/HDR10+: {gpu.supports_dynamic_hdr_encode ? yesLabel : noLabel}
                        </span>
                      </div>
                      {(gpu.supports_h264_decode ||
                        gpu.supports_hevc_decode ||
                        gpu.supports_hevc_10bit_decode ||
                        gpu.supports_av1_decode ||
                        gpu.supports_vp9_decode) && (
                        <div className="badge-row">
                          <span className="prop-label" style={{ minWidth: 50, fontSize: 10.5 }}>
                            {t("system.gpuDecodeLabel")}
                          </span>
                          <span className="badge badge-info">
                            H.264: {gpu.supports_h264_decode ? yesLabel : noLabel}
                          </span>
                          <span className="badge badge-info">
                            HEVC 10-bit: {gpu.supports_hevc_10bit_decode ? yesLabel : noLabel}
                          </span>
                          <span
                            className={`badge ${
                              gpu.supports_av1_decode ? "badge-hdr" : "badge-info"
                            }`}
                          >
                            AV1: {gpu.supports_av1_decode ? yesLabel : noLabel}
                          </span>
                          <span className="badge badge-info">
                            VP9: {gpu.supports_vp9_decode ? yesLabel : noLabel}
                          </span>
                        </div>
                      )}
                    </div>
                  );
                })}

                {hardware.warnings.map((w, i) => (
                  <div key={i} className="alert-box warn">
                    {w}
                  </div>
                ))}
              </>
            )}
          </div>
        </div>
      </div>

      {/* External tools table */}
      <div className="panel-box" style={{ flex: 1 }}>
        <div className="panel-header">
          <span>{t("system.toolchainPanel", { count: toolchain?.tools.length ?? 0 })}</span>
          <span className="mono" style={{ fontWeight: 400, color: "var(--text-secondary)" }}>
            {toolchain?.search_dirs.join(" • ")}
          </span>
        </div>
        <div className="table-scroll">
          <table className="data-table">
            <thead>
              <tr>
                <th>{t("system.col.status")}</th>
                <th>{t("system.col.binary")}</th>
                <th>{t("system.col.role")}</th>
                <th>{t("system.col.source")}</th>
                <th>{t("system.col.version")}</th>
                <th>{t("system.col.detectedPath")}</th>
              </tr>
            </thead>
            <tbody>
              {(toolchain?.tools ?? []).map((tItem) => (
                <tr key={tItem.kind}>
                  <td>
                    <span
                      className={`badge ${
                        tItem.available ? "badge-hdr" : tItem.required_core ? "badge-err" : "badge-warn"
                      }`}
                    >
                      {tItem.available ? "OK" : tItem.required_core ? "MISS" : "OPT"}
                    </span>
                  </td>
                  <td className="mono">{tItem.filename}</td>
                  <td>{tItem.required_core ? t("system.roleCore") : t("system.roleOptional")}</td>
                  <td className="mono">{tItem.source}</td>
                  <td
                    className="mono"
                    style={{
                      maxWidth: 260,
                      overflow: "hidden",
                      textOverflow: "ellipsis",
                      whiteSpace: "nowrap",
                    }}
                    title={tItem.version ?? tItem.error ?? ""}
                  >
                    {tItem.version ?? tItem.error ?? "-"}
                  </td>
                  <td className="mono">{tItem.path ?? "-"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
};
