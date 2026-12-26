import React, { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import logoUrl from "../assets/logo.png";
import { useI18n } from "../i18n";
import type {
  AppMeta,
  AppNavSection,
  DaemonConnectionInfo,
  UpdateReleaseInfo,
} from "../types/ipc";

interface MenuBarProps {
  meta: AppMeta | null;
  daemonInfo: DaemonConnectionInfo | null;
  activeNav: AppNavSection;
  availableUpdate: UpdateReleaseInfo | null;
  onNavigate: (section: AppNavSection) => void;
  onNewMuxTab: () => void;
  onAddSourceFiles: () => void;
  onOpenJobSpec: () => void;
  onSaveJobSpec: () => void;
  onValidateCurrent: () => void;
  onPlanCurrent: () => void;
  onStartMuxCurrent: () => void;
  onReconnectDaemon: () => void;
  onCheckUpdates: () => void;
  onOpenUpdateModal: () => void;
  onQuitApp: () => void;
}

type OpenMenu = "file" | "mux" | "tools" | "help" | null;

export const MenuBar: React.FC<MenuBarProps> = React.memo(({
  meta,
  daemonInfo,
  activeNav,
  availableUpdate,
  onNavigate,
  onNewMuxTab,
  onAddSourceFiles,
  onOpenJobSpec,
  onSaveJobSpec,
  onValidateCurrent,
  onPlanCurrent,
  onStartMuxCurrent,
  onReconnectDaemon,
  onCheckUpdates,
  onOpenUpdateModal,
  onQuitApp,
}) => {
  const { t } = useI18n();
  const [openMenu, setOpenMenu] = useState<OpenMenu>(null);
  const [showAbout, setShowAbout] = useState(false);
  const barRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const onDocClick = (e: MouseEvent) => {
      if (barRef.current && !barRef.current.contains(e.target as Node)) {
        setOpenMenu(null);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    return () => document.removeEventListener("mousedown", onDocClick);
  }, []);

  const runAndClose = (fn: () => void) => {
    setOpenMenu(null);
    fn();
  };

  const isMux = activeNav === "multiplexer";

  return (
    <>
      <header className="menu-bar" ref={barRef}>
        <div className="menu-bar-left">
          <div className="menu-item-wrap">
            <button
              className={`menu-trigger ${openMenu === "file" ? "open" : ""}`}
              onClick={() => setOpenMenu(openMenu === "file" ? null : "file")}
            >
              {t("menu.file")}
            </button>
            {openMenu === "file" && (
              <div className="menu-dropdown">
                <button className="menu-action" onClick={() => runAndClose(onNewMuxTab)}>
                  <span>{t("menu.newMuxTab")}</span>
                  <span className="menu-shortcut">Ctrl+N</span>
                </button>
                <button className="menu-action" onClick={() => runAndClose(onOpenJobSpec)}>
                  <span>{t("menu.openJobSpec")}</span>
                </button>
                <button
                  className="menu-action"
                  disabled={!isMux}
                  onClick={() => runAndClose(onSaveJobSpec)}
                >
                  <span>{t("menu.saveJobSpec")}</span>
                </button>
                <div className="menu-sep" />
                <button className="menu-action" onClick={() => runAndClose(onReconnectDaemon)}>
                  <span>{t("menu.reconnectDaemon")}</span>
                </button>
                <button
                  className="menu-action"
                  onClick={() => runAndClose(() => onNavigate("settings"))}
                >
                  <span>{t("menu.settings")}</span>
                </button>
                <div className="menu-sep" />
                <button className="menu-action" onClick={() => runAndClose(onQuitApp)}>
                  <span>{t("menu.quit")}</span>
                  <span className="menu-shortcut">Alt+F4</span>
                </button>
              </div>
            )}
          </div>

          <div className="menu-item-wrap">
            <button
              className={`menu-trigger ${openMenu === "mux" ? "open" : ""}`}
              onClick={() => setOpenMenu(openMenu === "mux" ? null : "mux")}
            >
              {t("menu.multiplexer")}
            </button>
            {openMenu === "mux" && (
              <div className="menu-dropdown">
                <button
                  className="menu-action"
                  disabled={!isMux}
                  onClick={() => runAndClose(onAddSourceFiles)}
                >
                  <span>{t("menu.addSourceFiles")}</span>
                </button>
                <button
                  className="menu-action"
                  disabled={!isMux}
                  onClick={() => runAndClose(onValidateCurrent)}
                >
                  <span>{t("menu.preflightValidation")}</span>
                </button>
                <button
                  className="menu-action"
                  disabled={!isMux}
                  onClick={() => runAndClose(onPlanCurrent)}
                >
                  <span>{t("menu.dagPreview")}</span>
                </button>
                <div className="menu-sep" />
                <button
                  className="menu-action"
                  disabled={!isMux}
                  onClick={() => runAndClose(onStartMuxCurrent)}
                >
                  <span>{t("menu.startMux")}</span>
                </button>
              </div>
            )}
          </div>

          <div className="menu-item-wrap">
            <button
              className={`menu-trigger ${openMenu === "tools" ? "open" : ""}`}
              onClick={() => setOpenMenu(openMenu === "tools" ? null : "tools")}
            >
              {t("menu.tools")}
            </button>
            {openMenu === "tools" && (
              <div className="menu-dropdown">
                <button className="menu-action" onClick={() => runAndClose(() => onNavigate("multiplexer"))}>
                  <span>{t("menu.tools.multiplexer")}</span>
                </button>
                <button className="menu-action" onClick={() => runAndClose(() => onNavigate("queue"))}>
                  <span>{t("menu.tools.queue")}</span>
                </button>
                <button className="menu-action" onClick={() => runAndClose(() => onNavigate("info"))}>
                  <span>{t("menu.tools.info")}</span>
                </button>
                <button className="menu-action" onClick={() => runAndClose(() => onNavigate("batch"))}>
                  <span>{t("menu.tools.batch")}</span>
                </button>
                <button className="menu-action" onClick={() => runAndClose(() => onNavigate("presets"))}>
                  <span>{t("menu.tools.presets")}</span>
                </button>
                <button className="menu-action" onClick={() => runAndClose(() => onNavigate("system"))}>
                  <span>{t("menu.tools.system")}</span>
                </button>
                <div className="menu-sep" />
                <button className="menu-action" onClick={() => runAndClose(() => onNavigate("settings"))}>
                  <span>{t("menu.tools.settings")}</span>
                </button>
              </div>
            )}
          </div>

          <div className="menu-item-wrap">
            <button
              className={`menu-trigger ${openMenu === "help" ? "open" : ""}`}
              onClick={() => setOpenMenu(openMenu === "help" ? null : "help")}
            >
              {t("menu.help")}
            </button>
            {openMenu === "help" && (
              <div className="menu-dropdown">
                <button className="menu-action" onClick={() => runAndClose(onCheckUpdates)}>
                  <span>{t("menu.checkUpdates")}</span>
                </button>
                <div className="menu-sep" />
                <button className="menu-action" onClick={() => runAndClose(() => setShowAbout(true))}>
                  <span>{t("menu.about")}</span>
                </button>
              </div>
            )}
          </div>
        </div>

        <div className="menu-bar-right">
          {availableUpdate && (
            <button
              type="button"
              className="update-pill"
              onClick={onOpenUpdateModal}
              title={t("update.modalTitle")}
            >
              {t("menu.updateAvailablePill", { version: availableUpdate.version })}
            </button>
          )}
          <span>
            NexusMuxer v{meta?.app_version ?? "1.5.3"} • IPC v
            {meta?.protocol_version ?? "1.11.0"}
          </span>
        </div>
      </header>

      {showAbout && (
        <div className="modal-backdrop" onClick={() => setShowAbout(false)}>
          <div className="modal-window" onClick={(e) => e.stopPropagation()}>
            <div className="modal-header">
              <span>{t("about.title")}</span>
              <button className="btn btn-sm btn-icon" onClick={() => setShowAbout(false)}>
                <X size={14} />
              </button>
            </div>
            <div className="modal-body">
              <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
                <img
                  src={logoUrl}
                  alt="NexusMuxer"
                  style={{ width: 52, height: 52, borderRadius: 12, flexShrink: 0 }}
                />
                <div>
                  <div style={{ fontSize: 15, fontWeight: 700 }}>
                    NexusMuxer (NexMux) v{meta?.app_version ?? "1.5.3"}
                  </div>
                  <div style={{ color: "var(--text-secondary)", marginTop: 2 }}>
                    {t("about.subtitle")}
                  </div>
                </div>
              </div>
              <div className="kv-info-grid">
                <span className="prop-label">{t("about.author")}</span>
                <span>Edoardo Flore</span>
                <span className="prop-label">{t("about.guiVersion")}</span>
                <span className="mono">{meta?.app_version ?? "1.5.3"}</span>
                <span className="prop-label">{t("about.daemonVersion")}</span>
                <span className="mono">{daemonInfo?.daemon_version ?? "-"}</span>
                <span className="prop-label">{t("about.ipcProtocol")}</span>
                <span className="mono">{meta?.protocol_version ?? "1.11.0"} (NDJSON Named Pipe)</span>
                <span className="prop-label">{t("about.namedPipe")}</span>
                <span className="mono">{meta?.pipe_name ?? "\\\\.\\pipe\\nexusmuxer-ipc"}</span>
                <span className="prop-label">{t("about.codeLicense")}</span>
                <span className="mono">MIT OR Apache-2.0</span>
              </div>
              <div className="alert-box" style={{ fontSize: 11.5, color: "var(--text-secondary)" }}>
                <strong>{t("about.trademarkNoticeTitle")}</strong> {t("about.trademarkNoticeBody")}
              </div>
              <div style={{ display: "flex", justifyContent: "flex-end" }}>
                <button className="btn btn-primary" onClick={() => setShowAbout(false)}>
                  {t("common.close")}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </>
  );
});
