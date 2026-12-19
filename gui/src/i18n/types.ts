import type { en } from "./locales/en";

export type Locale = "en" | "it" | "es" | "fr" | "pt" | "zh" | "de" | "ru";

export interface LocaleMeta {
  code: Locale;
  nativeName: string;
  englishName: string;
  bcp47: string;
  defaultMediaLanguages: string;
}

export const LOCALE_METAS: readonly LocaleMeta[] = [
  {
    code: "en",
    nativeName: "English",
    englishName: "English",
    bcp47: "en-US",
    defaultMediaLanguages: "eng",
  },
  {
    code: "it",
    nativeName: "Italiano",
    englishName: "Italian",
    bcp47: "it-IT",
    defaultMediaLanguages: "ita, eng",
  },
  {
    code: "es",
    nativeName: "Español",
    englishName: "Spanish",
    bcp47: "es-ES",
    defaultMediaLanguages: "spa, eng",
  },
  {
    code: "fr",
    nativeName: "Français",
    englishName: "French",
    bcp47: "fr-FR",
    defaultMediaLanguages: "fra, eng",
  },
  {
    code: "pt",
    nativeName: "Português",
    englishName: "Portuguese",
    bcp47: "pt-PT",
    defaultMediaLanguages: "por, eng",
  },
  {
    code: "zh",
    nativeName: "简体中文",
    englishName: "Chinese (Simplified)",
    bcp47: "zh-CN",
    defaultMediaLanguages: "zho, eng",
  },
  {
    code: "de",
    nativeName: "Deutsch",
    englishName: "German",
    bcp47: "de-DE",
    defaultMediaLanguages: "deu, eng",
  },
  {
    code: "ru",
    nativeName: "Русский",
    englishName: "Russian",
    bcp47: "ru-RU",
    defaultMediaLanguages: "rus, eng",
  },
];

export type TranslationKey = keyof typeof en;
export type TranslationDictionary = Record<TranslationKey, string>;
