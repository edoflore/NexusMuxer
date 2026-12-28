import type { ComboboxOption } from "../components/ThemedCombobox";
import type {
  DolbyVisionProfile,
  NormalizedTrackOperation,
  Track,
  TrackAutoNamerConfig,
  TrackFlagsRfc9559,
  TrackRowState,
} from "../types/ipc";

export const BCP47_LANGUAGE_OPTIONS: readonly ComboboxOption[] = [
  { value: "it", label: "Italian (it)" },
  { value: "it-IT", label: "Italian — Italy (it-IT)" },
  { value: "en", label: "English (en)" },
  { value: "en-US", label: "English — United States (en-US)" },
  { value: "en-GB", label: "English — United Kingdom (en-GB)" },
  { value: "en-AU", label: "English — Australia (en-AU)" },
  { value: "es", label: "Spanish (es)" },
  { value: "es-ES", label: "Spanish — Spain (es-ES)" },
  { value: "es-419", label: "Spanish — Latin America (es-419)" },
  { value: "es-MX", label: "Spanish — Mexico (es-MX)" },
  { value: "pt", label: "Portuguese (pt)" },
  { value: "pt-BR", label: "Portuguese — Brazil (pt-BR)" },
  { value: "pt-PT", label: "Portuguese — Portugal (pt-PT)" },
  { value: "fr", label: "French (fr)" },
  { value: "fr-FR", label: "French — France (fr-FR)" },
  { value: "fr-CA", label: "French — Canada (fr-CA)" },
  { value: "de", label: "German (de)" },
  { value: "de-DE", label: "German — Germany (de-DE)" },
  { value: "de-AT", label: "German — Austria (de-AT)" },
  { value: "de-CH", label: "German — Switzerland (de-CH)" },
  { value: "zh-Hans", label: "Chinese — Simplified (zh-Hans)" },
  { value: "zh-Hant", label: "Chinese — Traditional (zh-Hant)" },
  { value: "ja", label: "Japanese (ja)" },
  { value: "ja-JP", label: "Japanese — Japan (ja-JP)" },
  { value: "ko", label: "Korean (ko)" },
  { value: "ko-KR", label: "Korean — Korea (ko-KR)" },
  { value: "ru", label: "Russian (ru)" },
  { value: "ru-RU", label: "Russian — Russia (ru-RU)" },
  { value: "nl", label: "Dutch (nl)" },
  { value: "pl", label: "Polish (pl)" },
  { value: "sv", label: "Swedish (sv)" },
  { value: "nb", label: "Norwegian (nb)" },
  { value: "da", label: "Danish (da)" },
  { value: "fi", label: "Finnish (fi)" },
  { value: "cs", label: "Czech (cs)" },
  { value: "hu", label: "Hungarian (hu)" },
  { value: "ro", label: "Romanian (ro)" },
  { value: "el", label: "Greek (el)" },
  { value: "tr", label: "Turkish (tr)" },
  { value: "ar", label: "Arabic (ar)" },
  { value: "he", label: "Hebrew (he)" },
  { value: "hi", label: "Hindi (hi)" },
  { value: "th", label: "Thai (th)" },
  { value: "vi", label: "Vietnamese (vi)" },
  { value: "uk", label: "Ukrainian (uk)" },
  { value: "ca", label: "Catalan (ca)" },
  { value: "und", label: "Undetermined (und)" },
];

export const DEFAULT_AUTO_NAMER_CONFIG: Required<TrackAutoNamerConfig> = {
  preset_style: "clean_studio",
  audio_template: "{lang} · {codec} {channels} {atmos} ({flags})",
  subtitle_template: "{lang} ({flags})",
  video_template: "{res} · {codec} · {hdr}",
  apply_audio: true,
  apply_subtitles: true,
  apply_video: false,
  only_unnamed: false,
};

export interface AutoNamerPresetDef {
  id: string;
  labelKey: string;
  audio_template: string;
  subtitle_template: string;
  video_template: string;
}

export const AUTO_NAMER_PRESETS: readonly AutoNamerPresetDef[] = [
  {
    id: "clean_studio",
    labelKey: "autoNamer.preset.cleanStudio",
    audio_template: "{lang} · {codec} {channels} {atmos} ({flags})",
    subtitle_template: "{lang} ({flags})",
    video_template: "{res} · {codec} · {hdr}",
  },
  {
    id: "compact_english",
    labelKey: "autoNamer.preset.compactEnglish",
    audio_template: "{lang_en} {codec} {channels} {atmos}",
    subtitle_template: "{lang_en} {flags}",
    video_template: "{res} {hdr}",
  },
  {
    id: "technical_full",
    labelKey: "autoNamer.preset.technicalFull",
    audio_template: "{lang} ({lang_code}) · {codec} {channels} {atmos} [{bitrate}] ({flags})",
    subtitle_template: "{lang} ({lang_code}) · {codec} ({flags})",
    video_template: "{res} · {codec} · {hdr} [{bitrate}]",
  },
  {
    id: "media_server",
    labelKey: "autoNamer.preset.mediaServer",
    audio_template: "{lang} - {codec} {channels} {atmos} [{flags}]",
    subtitle_template: "{lang} [{flags}]",
    video_template: "{res} {codec} {hdr}",
  },
];

export const AUTO_NAMER_TOKENS: readonly string[] = [
  "{lang}",
  "{lang_en}",
  "{lang_code}",
  "{codec}",
  "{channels}",
  "{atmos}",
  "{bitrate}",
  "{flags}",
  "{res}",
  "{hdr}",
];

export function normalizeAutoNamerConfig(
  cfg?: TrackAutoNamerConfig | null
): Required<TrackAutoNamerConfig> {
  return {
    preset_style: cfg?.preset_style?.trim() || DEFAULT_AUTO_NAMER_CONFIG.preset_style,
    audio_template:
      typeof cfg?.audio_template === "string"
        ? cfg.audio_template
        : DEFAULT_AUTO_NAMER_CONFIG.audio_template,
    subtitle_template:
      typeof cfg?.subtitle_template === "string"
        ? cfg.subtitle_template
        : DEFAULT_AUTO_NAMER_CONFIG.subtitle_template,
    video_template:
      typeof cfg?.video_template === "string"
        ? cfg.video_template
        : DEFAULT_AUTO_NAMER_CONFIG.video_template,
    apply_audio: cfg?.apply_audio ?? DEFAULT_AUTO_NAMER_CONFIG.apply_audio,
    apply_subtitles: cfg?.apply_subtitles ?? DEFAULT_AUTO_NAMER_CONFIG.apply_subtitles,
    apply_video: cfg?.apply_video ?? DEFAULT_AUTO_NAMER_CONFIG.apply_video,
    only_unnamed: cfg?.only_unnamed ?? DEFAULT_AUTO_NAMER_CONFIG.only_unnamed,
  };
}

/** Canonicalizes a language tag (ISO 639-1/2 or regional BCP 47) identically to the Rust backend. */
export function normalizeBcp47Tag(raw: string): string {
  const trimmed = raw.trim().replace(/_/g, "-");
  if (!trimmed) return "und";
  const lower = trimmed.toLowerCase();
  const exactMap: Record<string, string> = {
    ita: "it",
    it: "it",
    "it-it": "it-IT",
    eng: "en",
    en: "en",
    "en-us": "en-US",
    "en-gb": "en-GB",
    "en-au": "en-AU",
    spa: "es",
    es: "es",
    "es-es": "es-ES",
    "es-419": "es-419",
    "es-mx": "es-MX",
    por: "pt",
    pt: "pt",
    "pt-br": "pt-BR",
    "pt-pt": "pt-PT",
    fra: "fr",
    fre: "fr",
    fr: "fr",
    "fr-fr": "fr-FR",
    "fr-ca": "fr-CA",
    deu: "de",
    ger: "de",
    de: "de",
    "de-de": "de-DE",
    "de-at": "de-AT",
    "de-ch": "de-CH",
    zho: "zh",
    chi: "zh",
    zh: "zh",
    "zh-cn": "zh-Hans",
    "zh-hans": "zh-Hans",
    "zh-sg": "zh-Hans",
    "zh-tw": "zh-Hant",
    "zh-hk": "zh-Hant",
    "zh-hant": "zh-Hant",
    jpn: "ja",
    ja: "ja",
    "ja-jp": "ja-JP",
    kor: "ko",
    ko: "ko",
    "ko-kr": "ko-KR",
    rus: "ru",
    ru: "ru",
    "ru-ru": "ru-RU",
    nld: "nl",
    dut: "nl",
    nl: "nl",
    "nl-nl": "nl-NL",
    pol: "pl",
    pl: "pl",
    "pl-pl": "pl-PL",
    swe: "sv",
    sv: "sv",
    "sv-se": "sv-SE",
    nor: "nb",
    nb: "nb",
    no: "nb",
    dan: "da",
    da: "da",
    fin: "fi",
    fi: "fi",
    ces: "cs",
    cze: "cs",
    cs: "cs",
    hun: "hu",
    hu: "hu",
    ron: "ro",
    rum: "ro",
    ro: "ro",
    ell: "el",
    gre: "el",
    el: "el",
    tur: "tr",
    tr: "tr",
    "tr-tr": "tr-TR",
    ara: "ar",
    ar: "ar",
    "ar-sa": "ar-SA",
    heb: "he",
    he: "he",
    hin: "hi",
    hi: "hi",
    tha: "th",
    th: "th",
    vie: "vi",
    vi: "vi",
    ukr: "uk",
    uk: "uk",
    cat: "ca",
    ca: "ca",
    und: "und",
    unknown: "und",
  };
  if (exactMap[lower]) return exactMap[lower];

  const parts = trimmed.split("-").filter(Boolean);
  if (parts.length === 0) return "und";
  return parts
    .map((part, idx) => {
      if (idx === 0) return part.toLowerCase();
      if (part.length === 4 && /^[a-zA-Z]+$/.test(part)) {
        return part[0].toUpperCase() + part.slice(1).toLowerCase();
      }
      if (part.length === 2 && /^[a-zA-Z]+$/.test(part)) {
        return part.toUpperCase();
      }
      return part.toLowerCase();
    })
    .join("-");
}

function langDisplayNative(bcp47: string): string {
  const map: Record<string, string> = {
    it: "Italiano",
    "it-it": "Italiano",
    en: "English",
    "en-us": "English",
    "en-au": "English",
    "en-gb": "English (UK)",
    es: "Español",
    "es-es": "Español",
    "es-419": "Español (Latinoamérica)",
    "es-mx": "Español (México)",
    pt: "Português",
    "pt-pt": "Português",
    "pt-br": "Português (Brasil)",
    fr: "Français",
    "fr-fr": "Français",
    "fr-ca": "Français (Canada)",
    de: "Deutsch",
    "de-de": "Deutsch",
    "de-at": "Deutsch",
    "de-ch": "Deutsch",
    zh: "中文 (简体)",
    "zh-hans": "中文 (简体)",
    "zh-hant": "中文 (繁體)",
    ja: "日本語",
    "ja-jp": "日本語",
    ko: "한국어",
    "ko-kr": "한국어",
    ru: "Русский",
    "ru-ru": "Русский",
    nl: "Nederlands",
    "nl-nl": "Nederlands",
    pl: "Polski",
    "pl-pl": "Polski",
    sv: "Svenska",
    "sv-se": "Svenska",
    nb: "Norsk",
    no: "Norsk",
    nor: "Norsk",
    da: "Dansk",
    dan: "Dansk",
    fi: "Suomi",
    fin: "Suomi",
    cs: "Čeština",
    ces: "Čeština",
    hu: "Magyar",
    hun: "Magyar",
    ro: "Română",
    ron: "Română",
    el: "Ελληνικά",
    ell: "Ελληνικά",
    tr: "Türkçe",
    "tr-tr": "Türkçe",
    ar: "العربية",
    "ar-sa": "العربية",
    he: "עברית",
    heb: "עברית",
    hi: "हिन्दी",
    hin: "हिन्दी",
    th: "ไทย",
    tha: "ไทย",
    vi: "Tiếng Việt",
    vie: "Tiếng Việt",
    uk: "Українська",
    ukr: "Українська",
    ca: "Català",
    cat: "Català",
  };
  return map[bcp47.toLowerCase()] ?? "";
}

function langDisplayEnglish(bcp47: string): string {
  const map: Record<string, string> = {
    it: "Italian",
    "it-it": "Italian",
    en: "English",
    "en-us": "English",
    "en-au": "English",
    "en-gb": "English (UK)",
    es: "Spanish",
    "es-es": "Spanish",
    "es-419": "Spanish (Latin America)",
    "es-mx": "Spanish (Mexico)",
    pt: "Portuguese",
    "pt-pt": "Portuguese",
    "pt-br": "Portuguese (Brazil)",
    fr: "French",
    "fr-fr": "French",
    "fr-ca": "French (Canada)",
    de: "German",
    "de-de": "German",
    "de-at": "German",
    "de-ch": "German",
    zh: "Chinese (Simplified)",
    "zh-hans": "Chinese (Simplified)",
    "zh-hant": "Chinese (Traditional)",
    ja: "Japanese",
    "ja-jp": "Japanese",
    ko: "Korean",
    "ko-kr": "Korean",
    ru: "Russian",
    "ru-ru": "Russian",
    nl: "Dutch",
    "nl-nl": "Dutch",
    pl: "Polish",
    "pl-pl": "Polish",
    sv: "Swedish",
    "sv-se": "Swedish",
    nb: "Norwegian",
    no: "Norwegian",
    nor: "Norwegian",
    da: "Danish",
    dan: "Danish",
    fi: "Finnish",
    fin: "Finnish",
    cs: "Czech",
    ces: "Czech",
    hu: "Hungarian",
    hun: "Hungarian",
    ro: "Romanian",
    ron: "Romanian",
    el: "Greek",
    ell: "Greek",
    tr: "Turkish",
    "tr-tr": "Turkish",
    ar: "Arabic",
    "ar-sa": "Arabic",
    he: "Hebrew",
    heb: "Hebrew",
    hi: "Hindi",
    hin: "Hindi",
    th: "Thai",
    tha: "Thai",
    vi: "Vietnamese",
    vie: "Vietnamese",
    uk: "Ukrainian",
    ukr: "Ukrainian",
    ca: "Catalan",
    cat: "Catalan",
  };
  return map[bcp47.toLowerCase()] ?? "";
}

function formatChannels(channels: number): string {
  switch (channels) {
    case 8:
      return "7.1";
    case 6:
      return "5.1";
    case 2:
      return "2.0";
    case 1:
      return "1.0";
    case 0:
      return "";
    default:
      return `${channels}ch`;
  }
}

function formatShortCodec(track: Track): string {
  const low = `${track.codec_name} ${track.codec_id}`.toLowerCase();
  if (track.kind === "audio") {
    if (low.includes("truehd") || low.includes("mlp")) return "TrueHD";
    if (low.includes("e-ac-3") || low.includes("eac3") || low.includes("ec-3")) return "E-AC3";
    if (low.includes("ac-3") || low.includes("ac3")) return "AC3";
    if (low.includes("dts-hd ma") || low.includes("dts-hd master")) return "DTS-HD MA";
    if (low.includes("dts-hd hra") || low.includes("dts-hd high")) return "DTS-HD HRA";
    if (low.includes("dts")) return "DTS";
    if (low.includes("flac")) return "FLAC";
    if (low.includes("opus")) return "Opus";
    if (low.includes("aac")) return "AAC";
    if (low.includes("alac")) return "ALAC";
    if (low.includes("pcm") || low.includes("wav")) return "PCM";
    return track.codec_name;
  }
  if (track.kind === "video") {
    if (low.includes("hevc") || low.includes("h265") || low.includes("h.265")) return "HEVC";
    if (low.includes("avc") || low.includes("h264") || low.includes("h.264")) return "H.264";
    if (low.includes("av1")) return "AV1";
    if (low.includes("vp9")) return "VP9";
    return track.codec_name;
  }
  if (track.kind === "subtitle" && track.details.type === "subtitle") {
    return track.details.format.toUpperCase().replace("_", "/");
  }
  return track.codec_name;
}

function formatResolution(width: number, height: number): string {
  if (width >= 3800 || height >= 2000) return "4K UHD";
  if (width >= 2500 || height >= 1400) return "1440p";
  if (width >= 1900 || height >= 1000) return "1080p";
  if (width >= 1200 || height >= 700) return "720p";
  if (height > 0) return `${height}p`;
  return "";
}

function formatDvShort(p: DolbyVisionProfile): string {
  if (typeof p === "string") {
    switch (p) {
      case "profile4":
        return "DV P4";
      case "profile5":
        return "DV P5";
      case "profile7":
        return "DV P7";
      case "profile8_1":
        return "DV P8.1";
      case "profile8_2":
        return "DV P8.2";
      case "profile8_4":
        return "DV P8.4";
    }
  }
  return "DV";
}

function formatHdrLabel(track: Track): string {
  if (track.details.type !== "video") return "";
  const hdr = track.details.hdr;
  const parts: string[] = [];
  if (hdr.dolby_vision) {
    parts.push(formatDvShort(hdr.dolby_vision.profile));
  }
  if (hdr.has_hdr10_plus) {
    parts.push("HDR10+");
  } else if (hdr.is_hdr10 && !hdr.dolby_vision) {
    parts.push("HDR10");
  } else if (hdr.is_hlg && !hdr.dolby_vision) {
    parts.push("HLG");
  }
  return parts.join(" ");
}

function effectiveFlagsLabel(forced: boolean, flags: Required<TrackFlagsRfc9559>): string {
  const items: string[] = [];
  if (forced) items.push("Forced");
  if (flags.hearing_impaired) items.push("SDH");
  if (flags.commentary) items.push("Commentary");
  if (flags.visual_impaired) items.push("AD");
  if (flags.text_descriptions) items.push("Descriptions");
  if (flags.original && items.length === 0) items.push("Original");
  return items.join(", ");
}

function cleanupRenderedName(raw: string): string {
  let s = raw
    .replace(/\(\)/g, "")
    .replace(/\[\]/g, "")
    .replace(/\( \)/g, "")
    .replace(/\[ \]/g, "");
  while (s.includes("  ")) s = s.replace(/  /g, " ");
  while (s.includes("· ·")) s = s.replace(/· ·/g, "·");
  return s.trim().replace(/^[·\-|/]+|[·\-|/]+$/g, "").trim();
}

export function formatTrackNameFromTemplate(
  track: Track,
  op: NormalizedTrackOperation | null | undefined,
  config: Required<TrackAutoNamerConfig>
): string | null {
  let template = "";
  if (track.kind === "audio" && config.apply_audio) {
    template = config.audio_template;
  } else if (track.kind === "subtitle" && config.apply_subtitles) {
    template = config.subtitle_template;
  } else if (track.kind === "video" && config.apply_video) {
    template = config.video_template;
  } else {
    return null;
  }

  if (!template.trim()) return null;

  const currentTitle = (op?.override_title ?? track.title ?? "").trim();
  if (config.only_unnamed && currentTitle.length > 0) {
    return null;
  }

  const rawLang = op?.override_language ?? track.language ?? "und";
  const bcp47 = normalizeBcp47Tag(rawLang);
  const langNative = langDisplayNative(bcp47);
  const langEn = langDisplayEnglish(bcp47);

  const effForced = op?.set_forced ?? track.is_forced;
  const effFlags: Required<TrackFlagsRfc9559> = {
    commentary: op?.set_flags?.commentary ?? Boolean(track.flags?.commentary),
    hearing_impaired:
      op?.set_flags?.hearing_impaired ?? Boolean(track.flags?.hearing_impaired),
    visual_impaired:
      op?.set_flags?.visual_impaired ?? Boolean(track.flags?.visual_impaired),
    text_descriptions:
      op?.set_flags?.text_descriptions ?? Boolean(track.flags?.text_descriptions),
    original: op?.set_flags?.original ?? Boolean(track.flags?.original),
    enabled: op?.set_flags?.enabled ?? (track.flags?.enabled ?? true),
  };

  let channels = "";
  let atmos = "";
  let res = "";
  let hdr = "";

  if (track.details.type === "audio") {
    channels = formatChannels(track.details.channels);
    if (track.details.has_atmos) atmos = "Atmos";
    else if (track.details.has_dts_x) atmos = "DTS:X";
  } else if (track.details.type === "video") {
    res = formatResolution(track.details.width, track.details.height);
    hdr = formatHdrLabel(track);
  }

  const bitrate =
    track.bitrate_bps != null && track.bitrate_bps > 0
      ? track.bitrate_bps >= 1_000_000
        ? `${(track.bitrate_bps / 1_000_000).toFixed(1)} Mbps`
        : `${Math.floor(track.bitrate_bps / 1000)} kbps`
      : "";

  const rendered = template
    .replace(/\{lang\}/g, langNative)
    .replace(/\{lang_en\}/g, langEn)
    .replace(/\{lang_code\}/g, bcp47 === "und" ? "" : bcp47)
    .replace(/\{codec\}/g, formatShortCodec(track))
    .replace(/\{channels\}/g, channels)
    .replace(/\{atmos\}/g, atmos)
    .replace(/\{bitrate\}/g, bitrate)
    .replace(/\{flags\}/g, effectiveFlagsLabel(effForced, effFlags))
    .replace(/\{res\}/g, res)
    .replace(/\{hdr\}/g, hdr);

  const clean = cleanupRenderedName(rendered);
  return clean.length > 0 ? clean : null;
}

export function applyAutoNamerToRows(
  rows: TrackRowState[],
  config: Required<TrackAutoNamerConfig>
): { rows: TrackRowState[]; renamedCount: number } {
  let renamedCount = 0;
  const nextRows = rows.map((row) => {
    if (row.operation.action.op === "drop") return row;
    if (row.track.kind === "attachment" || row.track.kind === "chapters") return row;
    const nextName = formatTrackNameFromTemplate(row.track, row.operation, config);
    if (!nextName) return row;
    const current = (row.operation.override_title ?? row.track.title ?? "").trim();
    if (current === nextName) return row;
    renamedCount += 1;
    return {
      ...row,
      operation: {
        ...row.operation,
        override_title: nextName,
      },
    };
  });
  return { rows: nextRows, renamedCount };
}
