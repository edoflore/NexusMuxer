import React, { useState } from "react";
import { Check, Globe, Monitor, Moon, Palette, Sun } from "lucide-react";
import { LOCALE_METAS, useI18n, type Locale } from "../i18n";
import { useTheme } from "../theme";
import type { ThemePreference } from "../types/ipc";
import { extractErrorMessage } from "../utils/format";

interface SettingsViewProps {
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

export const SettingsView: React.FC<SettingsViewProps> = ({ onNotify }) => {
  const { locale, settingsPath, setLocale, t, tFor } = useI18n();
  const { preference: themePref, systemTheme, setTheme } = useTheme();
  const [saving, setSaving] = useState(false);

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
    <div className="view-page">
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
    </div>
  );
};
