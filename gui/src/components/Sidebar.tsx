import React from "react";
import {
  Cpu,
  FileSearch,
  FolderSync,
  ListChecks,
  Settings,
  Sliders,
  Wrench,
} from "lucide-react";
import { useI18n } from "../i18n";
import logoUrl from "../assets/logo.png";
import type { AppNavSection } from "../types/ipc";

interface SidebarProps {
  active: AppNavSection;
  onSelect: (section: AppNavSection) => void;
  activeJobsCount: number;
  toolchainReady: boolean;
}

export const Sidebar: React.FC<SidebarProps> = React.memo(({
  active,
  onSelect,
  activeJobsCount,
  toolchainReady,
}) => {
  const { t } = useI18n();

  const items: Array<{
    id: AppNavSection;
    label: string;
    icon: React.ReactNode;
    badge?: number;
    dot?: "ok" | "warn";
  }> = [
    {
      id: "multiplexer",
      label: t("nav.multiplexer"),
      icon: <Wrench size={22} />,
    },
    {
      id: "queue",
      label: t("nav.queue"),
      icon: <ListChecks size={22} />,
      badge: activeJobsCount > 0 ? activeJobsCount : undefined,
    },
    {
      id: "info",
      label: t("nav.info"),
      icon: <FileSearch size={22} />,
    },
    {
      id: "batch",
      label: t("nav.batch"),
      icon: <FolderSync size={22} />,
    },
    {
      id: "presets",
      label: t("nav.presets"),
      icon: <Sliders size={22} />,
    },
    {
      id: "system",
      label: t("nav.system"),
      icon: <Cpu size={22} />,
      dot: toolchainReady ? "ok" : "warn",
    },
  ];

  return (
    <aside className="left-rail" aria-label={t("nav.ariaLabel")}>
      <div className="sidebar-brand" title="NexusMuxer">
        <img src={logoUrl} alt="NexusMuxer" className="sidebar-brand-logo" />
      </div>
      {items.map((item) => (
        <button
          key={item.id}
          className={`rail-btn ${active === item.id ? "active" : ""}`}
          onClick={() => onSelect(item.id)}
          title={item.label}
        >
          {item.icon}
          <span className="rail-btn-label">{item.label}</span>
          {item.badge != null && <span className="rail-badge">{item.badge}</span>}
          {item.dot && <span className={`rail-dot ${item.dot}`} />}
        </button>
      ))}
      <div className="rail-spacer" />
      <button
        className={`rail-btn ${active === "settings" ? "active" : ""}`}
        onClick={() => onSelect("settings")}
        title={t("nav.settings")}
      >
        <Settings size={22} />
        <span className="rail-btn-label">{t("nav.settings")}</span>
      </button>
    </aside>
  );
});
