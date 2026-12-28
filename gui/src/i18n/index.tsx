import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";
import { ipcApi } from "../api/ipcClient";
import type { PresetInfo } from "../types/ipc";
import { de } from "./locales/de";
import { en } from "./locales/en";
import { es } from "./locales/es";
import { fr } from "./locales/fr";
import { it } from "./locales/it";
import { pt } from "./locales/pt";
import { ru } from "./locales/ru";
import { zh } from "./locales/zh";
import {
  LOCALE_METAS,
  type Locale,
  type LocaleMeta,
  type TranslationDictionary,
  type TranslationKey,
} from "./types";

const STORAGE_KEY = "nexusmuxer.language";

const DICTIONARIES: Record<Locale, TranslationDictionary> = {
  en,
  it,
  es,
  fr,
  pt,
  zh,
  de,
  ru,
};

export type TranslateFn = (
  key: TranslationKey,
  params?: Record<string, string | number>
) => string;

export function normalizeLocale(raw: string | null | undefined): Locale | null {
  if (!raw) return null;
  const clean = raw.trim().toLowerCase();
  if (!clean) return null;
  if (clean === "it" || clean === "italian" || clean.startsWith("it-")) return "it";
  if (clean === "en" || clean === "english" || clean.startsWith("en-")) return "en";
  if (clean === "es" || clean === "spanish" || clean.startsWith("es-")) return "es";
  if (clean === "fr" || clean === "french" || clean.startsWith("fr-")) return "fr";
  if (
    clean === "pt" ||
    clean === "portuguese" ||
    clean === "brazilianportuguese" ||
    clean.startsWith("pt-")
  ) {
    return "pt";
  }
  if (
    clean === "zh" ||
    clean === "chinese" ||
    clean === "chinesesimplified" ||
    clean.startsWith("zh-")
  ) {
    return "zh";
  }
  if (clean === "de" || clean === "german" || clean.startsWith("de-")) return "de";
  if (clean === "ru" || clean === "russian" || clean.startsWith("ru-")) return "ru";
  return null;
}

function readCachedLocale(): Locale | null {
  try {
    return normalizeLocale(localStorage.getItem(STORAGE_KEY));
  } catch {
    return null;
  }
}

function writeCachedLocale(locale: Locale): void {
  try {
    localStorage.setItem(STORAGE_KEY, locale);
  } catch {
    // Ignore storage errors
  }
}

const BUILTIN_PRESET_KEY_PREFIX: Record<string, string> = {
  universal_mp4_dv: "preset.universal_mp4_dv",
  audio_extract_eac3: "preset.audio_extract_eac3",
  audio_extract_wav24: "preset.audio_extract_wav24",
  pure_demux_all: "preset.pure_demux_all",
};

interface I18nContextValue {
  locale: Locale;
  localeMeta: LocaleMeta;
  settingsPath: string | null;
  setLocale: (next: Locale) => Promise<void>;
  t: TranslateFn;
  tFor: (targetLocale: Locale, key: TranslationKey, params?: Record<string, string | number>) => string;
  translatePreset: (preset: PresetInfo) => PresetInfo;
  formatTrackKind: (kind: string) => string;
}

const I18nContext = createContext<I18nContextValue | null>(null);

function formatTemplate(
  template: string,
  params?: Record<string, string | number>
): string {
  if (!params) return template;
  return template.replace(/\{([a-zA-Z0-9_]+)\}/g, (_, k: string) =>
    k in params ? String(params[k]) : `{${k}}`
  );
}

export const I18nProvider: React.FC<{ children: React.ReactNode }> = ({ children }) => {
  const [locale, setLocaleState] = useState<Locale>(
    () => readCachedLocale() ?? "en"
  );
  const [settingsPath, setSettingsPath] = useState<string | null>(null);

  useEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);

  useEffect(() => {
    let mounted = true;
    ipcApi
      .getAppSettings()
      .then((res) => {
        if (!mounted) return;
        setSettingsPath(res.settings_path);
        const persisted = normalizeLocale(res.language);
        if (persisted) {
          // The language selected in the installer or saved in settings.json always takes priority
          setLocaleState(persisted);
          writeCachedLocale(persisted);
        }
      })
      .catch(() => {});

    return () => {
      mounted = false;
    };
  }, []);

  const setLocale = useCallback(async (next: Locale) => {
    setLocaleState(next);
    writeCachedLocale(next);
    const saved = await ipcApi.saveAppSettings(next);
    setSettingsPath(saved.settings_path);
  }, []);

  const tFor = useCallback(
    (
      targetLocale: Locale,
      key: TranslationKey,
      params?: Record<string, string | number>
    ) => {
      const dict = DICTIONARIES[targetLocale] ?? en;
      const raw = dict[key] ?? en[key] ?? key;
      return formatTemplate(raw, params);
    },
    []
  );

  const t: TranslateFn = useCallback(
    (key, params) => tFor(locale, key, params),
    [locale, tFor]
  );

  const translatePreset = useCallback(
    (preset: PresetInfo): PresetInfo => {
      if (preset.is_custom) return preset;
      const prefix = BUILTIN_PRESET_KEY_PREFIX[preset.id];
      if (!prefix) return preset;
      return {
        ...preset,
        name: t(`${prefix}.name` as TranslationKey),
        description: t(`${prefix}.desc` as TranslationKey),
        target_hint: t(`${prefix}.hint` as TranslationKey),
      };
    },
    [t]
  );

  const formatTrackKind = useCallback(
    (kind: string): string => {
      switch (kind.toLowerCase()) {
        case "video":
          return t("trackKind.video");
        case "audio":
          return t("trackKind.audio");
        case "subtitle":
          return t("trackKind.subtitle");
        case "chapters":
          return t("trackKind.chapters");
        case "attachment":
          return t("trackKind.attachment");
        case "attachments":
          return t("trackKind.attachments");
        default:
          return kind;
      }
    },
    [t]
  );

  const localeMeta = useMemo(
    () => LOCALE_METAS.find((m) => m.code === locale) ?? LOCALE_METAS[0],
    [locale]
  );

  const value = useMemo<I18nContextValue>(
    () => ({
      locale,
      localeMeta,
      settingsPath,
      setLocale,
      t,
      tFor,
      translatePreset,
      formatTrackKind,
    }),
    [locale, localeMeta, settingsPath, setLocale, t, tFor, translatePreset, formatTrackKind]
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
};

export function useI18n(): I18nContextValue {
  const ctx = useContext(I18nContext);
  if (!ctx) {
    throw new Error("useI18n must be used inside I18nProvider");
  }
  return ctx;
}

export { LOCALE_METAS };
export type { Locale, LocaleMeta, TranslationDictionary, TranslationKey };
