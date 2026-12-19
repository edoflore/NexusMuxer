export interface OcrLanguageOption {
  code: string;
  label: string;
}

/**
 * Primary languages shown at the top of the OCR dropdown menu.
 * Codes follow the ISO 639-2/T standard expected by SubtitleEdit / Tesseract.
 */
export const OCR_PRIMARY_LANGUAGES: readonly OcrLanguageOption[] = [
  { code: "eng", label: "English" },
  { code: "ita", label: "Italian" },
  { code: "fra", label: "French" },
  { code: "deu", label: "German" },
  { code: "spa", label: "Spanish" },
  { code: "por", label: "Portuguese" },
  { code: "jpn", label: "Japanese" },
  { code: "kor", label: "Korean" },
  { code: "chi_sim", label: "Chinese (Simplified)" },
  { code: "chi_tra", label: "Chinese (Traditional)" },
  { code: "rus", label: "Russian" },
];

/**
 * All other languages supported by SubtitleEdit / Tesseract (sorted alphabetically in English).
 */
export const OCR_OTHER_LANGUAGES: readonly OcrLanguageOption[] = [
  { code: "afr", label: "Afrikaans" },
  { code: "sqi", label: "Albanian" },
  { code: "amh", label: "Amharic" },
  { code: "grc", label: "Ancient Greek" },
  { code: "ara", label: "Arabic" },
  { code: "hye", label: "Armenian" },
  { code: "asm", label: "Assamese" },
  { code: "aze", label: "Azerbaijani" },
  { code: "eus", label: "Basque" },
  { code: "bel", label: "Belarusian" },
  { code: "ben", label: "Bengali" },
  { code: "bos", label: "Bosnian" },
  { code: "bul", label: "Bulgarian" },
  { code: "mya", label: "Burmese" },
  { code: "cat", label: "Catalan" },
  { code: "ceb", label: "Cebuano" },
  { code: "chr", label: "Cherokee" },
  { code: "hrv", label: "Croatian" },
  { code: "ces", label: "Czech" },
  { code: "dan", label: "Danish" },
  { code: "nld", label: "Dutch" },
  { code: "dzo", label: "Dzongkha" },
  { code: "epo", label: "Esperanto" },
  { code: "est", label: "Estonian" },
  { code: "fil", label: "Filipino / Tagalog" },
  { code: "fin", label: "Finnish" },
  { code: "glg", label: "Galician" },
  { code: "kat", label: "Georgian" },
  { code: "ell", label: "Greek (Modern)" },
  { code: "guj", label: "Gujarati" },
  { code: "heb", label: "Hebrew" },
  { code: "hin", label: "Hindi" },
  { code: "hun", label: "Hungarian" },
  { code: "isl", label: "Icelandic" },
  { code: "ind", label: "Indonesian" },
  { code: "gle", label: "Irish" },
  { code: "jav", label: "Javanese" },
  { code: "kan", label: "Kannada" },
  { code: "kaz", label: "Kazakh" },
  { code: "khm", label: "Khmer" },
  { code: "kur", label: "Kurdish" },
  { code: "kir", label: "Kyrgyz" },
  { code: "lao", label: "Lao" },
  { code: "lat", label: "Latin" },
  { code: "lav", label: "Latvian" },
  { code: "lit", label: "Lithuanian" },
  { code: "mkd", label: "Macedonian" },
  { code: "msa", label: "Malay" },
  { code: "mal", label: "Malayalam" },
  { code: "mlt", label: "Maltese" },
  { code: "mri", label: "Maori" },
  { code: "mar", label: "Marathi" },
  { code: "mon", label: "Mongolian" },
  { code: "nep", label: "Nepali" },
  { code: "nor", label: "Norwegian" },
  { code: "ori", label: "Oriya" },
  { code: "pus", label: "Pashto" },
  { code: "fas", label: "Persian (Farsi)" },
  { code: "pol", label: "Polish" },
  { code: "pan", label: "Punjabi" },
  { code: "ron", label: "Romanian" },
  { code: "san", label: "Sanskrit" },
  { code: "srp", label: "Serbian (Cyrillic)" },
  { code: "srp_latn", label: "Serbian (Latin)" },
  { code: "sin", label: "Sinhala" },
  { code: "slk", label: "Slovak" },
  { code: "slv", label: "Slovenian" },
  { code: "swa", label: "Swahili" },
  { code: "swe", label: "Swedish" },
  { code: "syr", label: "Syriac" },
  { code: "tgk", label: "Tajik" },
  { code: "tam", label: "Tamil" },
  { code: "tel", label: "Telugu" },
  { code: "tha", label: "Thai" },
  { code: "bod", label: "Tibetan" },
  { code: "tir", label: "Tigrinya" },
  { code: "tur", label: "Turkish" },
  { code: "ukr", label: "Ukrainian" },
  { code: "urd", label: "Urdu" },
  { code: "uig", label: "Uyghur" },
  { code: "uzb", label: "Uzbek" },
  { code: "vie", label: "Vietnamese" },
  { code: "cym", label: "Welsh" },
  { code: "yid", label: "Yiddish" },
];

export const ALL_OCR_LANGUAGES: readonly OcrLanguageOption[] = [
  ...OCR_PRIMARY_LANGUAGES,
  ...OCR_OTHER_LANGUAGES,
];

const KNOWN_OCR_CODES = new Set(ALL_OCR_LANGUAGES.map((l) => l.code));

const ISO_TO_TESSERACT: Record<string, string> = {
  af: "afr",
  am: "amh",
  ar: "ara",
  as: "asm",
  az: "aze",
  be: "bel",
  bn: "ben",
  bo: "bod",
  tib: "bod",
  bs: "bos",
  bg: "bul",
  ca: "cat",
  cs: "ces",
  cze: "ces",
  zh: "chi_sim",
  chi: "chi_sim",
  zho: "chi_sim",
  cy: "cym",
  wel: "cym",
  da: "dan",
  de: "deu",
  ger: "deu",
  dz: "dzo",
  el: "ell",
  gre: "ell",
  en: "eng",
  eo: "epo",
  et: "est",
  eu: "eus",
  baq: "eus",
  fa: "fas",
  per: "fas",
  tl: "fil",
  tgl: "fil",
  fi: "fin",
  fr: "fra",
  fre: "fra",
  ga: "gle",
  gl: "glg",
  gu: "guj",
  he: "heb",
  iw: "heb",
  hi: "hin",
  hr: "hrv",
  scr: "hrv",
  hu: "hun",
  hy: "hye",
  arm: "hye",
  id: "ind",
  in: "ind",
  is: "isl",
  ice: "isl",
  it: "ita",
  ja: "jpn",
  jv: "jav",
  ka: "kat",
  geo: "kat",
  kk: "kaz",
  km: "khm",
  kn: "kan",
  ko: "kor",
  ku: "kur",
  ky: "kir",
  la: "lat",
  lo: "lao",
  lt: "lit",
  lv: "lav",
  mk: "mkd",
  mac: "mkd",
  ml: "mal",
  mn: "mon",
  mr: "mar",
  ms: "msa",
  may: "msa",
  mt: "mlt",
  mi: "mri",
  mao: "mri",
  my: "mya",
  bur: "mya",
  nb: "nor",
  nn: "nor",
  no: "nor",
  ne: "nep",
  nl: "nld",
  dut: "nld",
  or: "ori",
  pa: "pan",
  pl: "pol",
  ps: "pus",
  pt: "por",
  ro: "ron",
  rum: "ron",
  ru: "rus",
  sa: "san",
  si: "sin",
  sk: "slk",
  slo: "slk",
  sl: "slv",
  sq: "sqi",
  alb: "sqi",
  sr: "srp",
  scc: "srp",
  sv: "swe",
  sw: "swa",
  ta: "tam",
  te: "tel",
  tg: "tgk",
  th: "tha",
  ti: "tir",
  tr: "tur",
  ug: "uig",
  uk: "ukr",
  ur: "urd",
  uz: "uzb",
  vi: "vie",
  yi: "yid",
};

/**
 * Normalizes a language code (ISO 639-1, BCP-47, ISO 639-2/B) to the ISO 639-2/T code
 * used by the OCR dropdown menu and SubtitleEdit/Tesseract.
 * Returns `""` if missing, `"und"`, `"unknown"`, or `"auto"`.
 */
export function normalizeOcrLanguageCode(raw: string | null | undefined): string {
  if (!raw) return "";
  const norm = raw.trim().toLowerCase().replace(/_/g, "-");
  if (!norm || norm === "und" || norm === "unknown" || norm === "auto") {
    return "";
  }
  if (
    norm === "zh-hans" ||
    norm === "zh-cn" ||
    norm === "zh-sg" ||
    norm === "chi-sim"
  ) {
    return "chi_sim";
  }
  if (
    norm === "zh-hant" ||
    norm === "zh-tw" ||
    norm === "zh-hk" ||
    norm === "zh-mo" ||
    norm === "chi-tra"
  ) {
    return "chi_tra";
  }
  if (norm === "sr-latn" || norm === "srp-latn") {
    return "srp_latn";
  }

  const base = norm.split("-")[0];
  return ISO_TO_TESSERACT[base] ?? base;
}

export function isKnownOcrLanguageCode(code: string): boolean {
  return KNOWN_OCR_CODES.has(code);
}

const TESSERACT_TO_BCP47: Record<string, string> = {
  chi_sim: "zh-Hans",
  chi_tra: "zh-Hant",
  srp_latn: "sr-Latn",
  grc: "grc",
  ceb: "ceb",
  chr: "chr",
  syr: "syr",
};

for (const [iso, tess] of Object.entries(ISO_TO_TESSERACT)) {
  if (iso.length === 2 && !TESSERACT_TO_BCP47[tess]) {
    TESSERACT_TO_BCP47[tess] = iso;
  }
}

function capitalizeFirst(text: string): string {
  if (!text) return text;
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export function getLocalizedOcrLanguages(bcp47: string): {
  primary: OcrLanguageOption[];
  other: OcrLanguageOption[];
} {
  let displayNames: Intl.DisplayNames | null = null;
  try {
    displayNames = new Intl.DisplayNames([bcp47], { type: "language" });
  } catch {
    displayNames = null;
  }

  const resolveLabel = (item: OcrLanguageOption): string => {
    if (!displayNames || bcp47.toLowerCase().startsWith("en")) {
      return item.label;
    }
    const tag = TESSERACT_TO_BCP47[item.code] ?? item.code;
    try {
      const name = displayNames.of(tag);
      if (name && name.toLowerCase() !== tag.toLowerCase()) {
        return capitalizeFirst(name);
      }
    } catch {
      // Fallback
    }
    return item.label;
  };

  const primary = OCR_PRIMARY_LANGUAGES.map((item) => ({
    code: item.code,
    label: resolveLabel(item),
  }));

  const other = OCR_OTHER_LANGUAGES.map((item) => ({
    code: item.code,
    label: resolveLabel(item),
  })).sort((a, b) => a.label.localeCompare(b.label, bcp47));

  return { primary, other };
}
