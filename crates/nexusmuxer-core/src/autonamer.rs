use nexusmuxer_protocol::{
    DolbyVisionProfile, JobSpec, MediaGraph, Track, TrackAutoNamerConfig, TrackDetails,
    TrackFlagsRfc9559, TrackKind, TrackOperation,
};

/// Canonicalizes a language tag (ISO 639-1, ISO 639-2/B/T, or regional BCP 47)
/// for Matroska v4 `LanguageIETF` / `--normalize-language-ietf canonical`.
pub fn normalize_bcp47_tag(raw: &str) -> String {
    let trimmed = raw.trim().replace('_', "-");
    if trimmed.is_empty() {
        return "und".into();
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "ita" | "it" => return "it".into(),
        "it-it" => return "it-IT".into(),
        "eng" | "en" => return "en".into(),
        "en-us" => return "en-US".into(),
        "en-gb" => return "en-GB".into(),
        "en-au" => return "en-AU".into(),
        "spa" | "es" => return "es".into(),
        "es-es" => return "es-ES".into(),
        "es-419" => return "es-419".into(),
        "es-mx" => return "es-MX".into(),
        "por" | "pt" => return "pt".into(),
        "pt-br" => return "pt-BR".into(),
        "pt-pt" => return "pt-PT".into(),
        "fra" | "fre" | "fr" => return "fr".into(),
        "fr-fr" => return "fr-FR".into(),
        "fr-ca" => return "fr-CA".into(),
        "deu" | "ger" | "de" => return "de".into(),
        "de-de" => return "de-DE".into(),
        "de-at" => return "de-AT".into(),
        "de-ch" => return "de-CH".into(),
        "zho" | "chi" | "zh" => return "zh".into(),
        "zh-cn" | "zh-hans" | "zh-sg" => return "zh-Hans".into(),
        "zh-tw" | "zh-hk" | "zh-hant" => return "zh-Hant".into(),
        "jpn" | "ja" => return "ja".into(),
        "ja-jp" => return "ja-JP".into(),
        "kor" | "ko" => return "ko".into(),
        "ko-kr" => return "ko-KR".into(),
        "rus" | "ru" => return "ru".into(),
        "ru-ru" => return "ru-RU".into(),
        "nld" | "dut" | "nl" => return "nl".into(),
        "nl-nl" => return "nl-NL".into(),
        "pol" | "pl" => return "pl".into(),
        "pl-pl" => return "pl-PL".into(),
        "swe" | "sv" => return "sv".into(),
        "sv-se" => return "sv-SE".into(),
        "nor" | "nb" | "no" => return "nb".into(),
        "dan" | "da" => return "da".into(),
        "fin" | "fi" => return "fi".into(),
        "ces" | "cze" | "cs" => return "cs".into(),
        "hun" | "hu" => return "hu".into(),
        "ron" | "rum" | "ro" => return "ro".into(),
        "ell" | "gre" | "el" => return "el".into(),
        "tur" | "tr" => return "tr".into(),
        "tr-tr" => return "tr-TR".into(),
        "ara" | "ar" => return "ar".into(),
        "ar-sa" => return "ar-SA".into(),
        "heb" | "he" => return "he".into(),
        "hin" | "hi" => return "hi".into(),
        "tha" | "th" => return "th".into(),
        "vie" | "vi" => return "vi".into(),
        "ukr" | "uk" => return "uk".into(),
        "cat" | "ca" => return "ca".into(),
        "und" | "unknown" => return "und".into(),
        _ => {}
    }

    // Generic BCP 47 casing: primary lowercase, 4-char script TitleCase, 2-char region UPPERCASE.
    let parts: Vec<&str> = trimmed.split('-').collect();
    let mut normalized = Vec::with_capacity(parts.len());
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            normalized.push(part.to_ascii_lowercase());
        } else if part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            let mut chars = part.chars();
            let first = chars.next().map(|c| c.to_ascii_uppercase()).unwrap_or_default();
            let rest: String = chars.map(|c| c.to_ascii_lowercase()).collect();
            normalized.push(format!("{first}{rest}"));
        } else if part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            normalized.push(part.to_ascii_uppercase());
        } else {
            normalized.push(part.to_ascii_lowercase());
        }
    }
    if normalized.is_empty() {
        "und".into()
    } else {
        normalized.join("-")
    }
}

/// Converts a BCP 47 language tag (e.g. `it-IT`, `es-419`, `pt-BR`, `zh-Hans`)
/// into a 3-letter ISO 639-2 code for MP4/MOV/TS muxers.
pub fn bcp47_to_iso639_2(raw: &str) -> String {
    let clean = raw.trim().to_ascii_lowercase().replace('_', "-");
    let primary = clean.split('-').next().unwrap_or("");
    match primary {
        "it" | "ita" => "ita",
        "en" | "eng" => "eng",
        "es" | "spa" => "spa",
        "pt" | "por" => "por",
        "fr" | "fra" | "fre" => "fra",
        "de" | "deu" | "ger" => "deu",
        "zh" | "zho" | "chi" => "zho",
        "ja" | "jpn" => "jpn",
        "ko" | "kor" => "kor",
        "ru" | "rus" => "rus",
        "nl" | "nld" | "dut" => "nld",
        "pl" | "pol" => "pol",
        "sv" | "swe" => "swe",
        "no" | "nb" | "nn" | "nor" => "nor",
        "da" | "dan" => "dan",
        "fi" | "fin" => "fin",
        "cs" | "ces" | "cze" => "ces",
        "hu" | "hun" => "hun",
        "ro" | "ron" | "rum" => "ron",
        "el" | "ell" | "gre" => "ell",
        "tr" | "tur" => "tur",
        "ar" | "ara" => "ara",
        "he" | "heb" => "heb",
        "hi" | "hin" => "hin",
        "th" | "tha" => "tha",
        "vi" | "vie" => "vie",
        "uk" | "ukr" => "ukr",
        "ca" | "cat" => "cat",
        "und" | "" => "und",
        other if other.len() == 3 && other.chars().all(|c| c.is_ascii_alphabetic()) => other,
        _ => "und",
    }
    .to_string()
}

fn lang_display_native(bcp47: &str) -> &'static str {
    match bcp47.to_ascii_lowercase().as_str() {
        "it" | "it-it" => "Italiano",
        "en" | "en-us" | "en-au" => "English",
        "en-gb" => "English (UK)",
        "es" | "es-es" => "Español",
        "es-419" => "Español (Latinoamérica)",
        "es-mx" => "Español (México)",
        "pt" | "pt-pt" => "Português",
        "pt-br" => "Português (Brasil)",
        "fr" | "fr-fr" => "Français",
        "fr-ca" => "Français (Canada)",
        "de" | "de-de" | "de-at" | "de-ch" => "Deutsch",
        "zh" | "zh-hans" => "中文 (简体)",
        "zh-hant" => "中文 (繁體)",
        "ja" | "ja-jp" => "日本語",
        "ko" | "ko-kr" => "한국어",
        "ru" | "ru-ru" => "Русский",
        "nl" | "nl-nl" => "Nederlands",
        "pl" | "pl-pl" => "Polski",
        "sv" | "sv-se" => "Svenska",
        "nb" | "no" | "nor" => "Norsk",
        "da" | "dan" => "Dansk",
        "fi" | "fin" => "Suomi",
        "cs" | "ces" => "Čeština",
        "hu" | "hun" => "Magyar",
        "ro" | "ron" => "Română",
        "el" | "ell" => "Ελληνικά",
        "tr" | "tr-tr" => "Türkçe",
        "ar" | "ar-sa" => "العربية",
        "he" | "heb" => "עברית",
        "hi" | "hin" => "हिन्दी",
        "th" | "tha" => "ไทย",
        "vi" | "vie" => "Tiếng Việt",
        "uk" | "ukr" => "Українська",
        "ca" | "cat" => "Català",
        _ => "",
    }
}

fn lang_display_english(bcp47: &str) -> &'static str {
    match bcp47.to_ascii_lowercase().as_str() {
        "it" | "it-it" => "Italian",
        "en" | "en-us" | "en-au" => "English",
        "en-gb" => "English (UK)",
        "es" | "es-es" => "Spanish",
        "es-419" => "Spanish (Latin America)",
        "es-mx" => "Spanish (Mexico)",
        "pt" | "pt-pt" => "Portuguese",
        "pt-br" => "Portuguese (Brazil)",
        "fr" | "fr-fr" => "French",
        "fr-ca" => "French (Canada)",
        "de" | "de-de" | "de-at" | "de-ch" => "German",
        "zh" | "zh-hans" => "Chinese (Simplified)",
        "zh-hant" => "Chinese (Traditional)",
        "ja" | "ja-jp" => "Japanese",
        "ko" | "ko-kr" => "Korean",
        "ru" | "ru-ru" => "Russian",
        "nl" | "nl-nl" => "Dutch",
        "pl" | "pl-pl" => "Polish",
        "sv" | "sv-se" => "Swedish",
        "nb" | "no" | "nor" => "Norwegian",
        "da" | "dan" => "Danish",
        "fi" | "fin" => "Finnish",
        "cs" | "ces" => "Czech",
        "hu" | "hun" => "Hungarian",
        "ro" | "ron" => "Romanian",
        "el" | "ell" => "Greek",
        "tr" | "tr-tr" => "Turkish",
        "ar" | "ar-sa" => "Arabic",
        "he" | "heb" => "Hebrew",
        "hi" | "hin" => "Hindi",
        "th" | "tha" => "Thai",
        "vi" | "vie" => "Vietnamese",
        "uk" | "ukr" => "Ukrainian",
        "ca" | "cat" => "Catalan",
        _ => "",
    }
}

fn format_channels(channels: u8) -> String {
    match channels {
        8 => "7.1".into(),
        6 => "5.1".into(),
        2 => "2.0".into(),
        1 => "1.0".into(),
        0 => String::new(),
        n => format!("{n}ch"),
    }
}

fn format_short_codec(track: &Track) -> String {
    let low = format!("{} {}", track.codec_name, track.codec_id).to_ascii_lowercase();
    match track.kind {
        TrackKind::Audio => {
            if low.contains("truehd") || low.contains("mlp") {
                "TrueHD".into()
            } else if low.contains("e-ac-3") || low.contains("eac3") || low.contains("ec-3") {
                "E-AC3".into()
            } else if low.contains("ac-3") || low.contains("ac3") {
                "AC3".into()
            } else if low.contains("dts-hd ma") || low.contains("dts-hd master") {
                "DTS-HD MA".into()
            } else if low.contains("dts-hd hra") || low.contains("dts-hd high") {
                "DTS-HD HRA".into()
            } else if low.contains("dts") {
                "DTS".into()
            } else if low.contains("flac") {
                "FLAC".into()
            } else if low.contains("opus") {
                "Opus".into()
            } else if low.contains("aac") {
                "AAC".into()
            } else if low.contains("alac") {
                "ALAC".into()
            } else if low.contains("pcm") || low.contains("wav") {
                "PCM".into()
            } else {
                track.codec_name.clone()
            }
        }
        TrackKind::Video => {
            if low.contains("hevc") || low.contains("h265") || low.contains("h.265") {
                "HEVC".into()
            } else if low.contains("avc") || low.contains("h264") || low.contains("h.264") {
                "H.264".into()
            } else if low.contains("av1") {
                "AV1".into()
            } else if low.contains("vp9") {
                "VP9".into()
            } else {
                track.codec_name.clone()
            }
        }
        TrackKind::Subtitle => match &track.details {
            TrackDetails::Subtitle(s) => format!("{:?}", s.format).to_ascii_uppercase(),
            _ => track.codec_name.clone(),
        },
        _ => track.codec_name.clone(),
    }
}

fn format_resolution(width: u32, height: u32) -> String {
    if width >= 3800 || height >= 2000 {
        "4K UHD".into()
    } else if width >= 2500 || height >= 1400 {
        "1440p".into()
    } else if width >= 1900 || height >= 1000 {
        "1080p".into()
    } else if width >= 1200 || height >= 700 {
        "720p".into()
    } else if height > 0 {
        format!("{height}p")
    } else {
        String::new()
    }
}

fn format_hdr_label(track: &Track) -> String {
    let TrackDetails::Video(v) = &track.details else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(dv) = &v.hdr.dolby_vision {
        let p = match dv.profile {
            DolbyVisionProfile::Profile4 => "DV P4",
            DolbyVisionProfile::Profile5 => "DV P5",
            DolbyVisionProfile::Profile7 => "DV P7",
            DolbyVisionProfile::Profile8_1 => "DV P8.1",
            DolbyVisionProfile::Profile8_2 => "DV P8.2",
            DolbyVisionProfile::Profile8_4 => "DV P8.4",
            DolbyVisionProfile::Other(_) => "DV",
        };
        parts.push(p);
    }
    if v.hdr.has_hdr10_plus {
        parts.push("HDR10+");
    } else if v.hdr.is_hdr10 && v.hdr.dolby_vision.is_none() {
        parts.push("HDR10");
    } else if v.hdr.is_hlg && v.hdr.dolby_vision.is_none() {
        parts.push("HLG");
    }
    parts.join(" ")
}

fn effective_flags_label(forced: bool, flags: TrackFlagsRfc9559) -> String {
    let mut items = Vec::new();
    if forced {
        items.push("Forced");
    }
    if flags.hearing_impaired {
        items.push("SDH");
    }
    if flags.commentary {
        items.push("Commentary");
    }
    if flags.visual_impaired {
        items.push("AD");
    }
    if flags.text_descriptions {
        items.push("Descriptions");
    }
    if flags.original && items.is_empty() {
        items.push("Original");
    }
    items.join(", ")
}

fn cleanup_rendered_name(raw: &str) -> String {
    // Strip empty parentheses/brackets left behind by blank optional tokens.
    let mut s = raw
        .replace("()", "")
        .replace("[]", "")
        .replace("( )", "")
        .replace("[ ]", "");
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    // Collapse orphaned separators like " ·  · " or leading/trailing separators.
    while s.contains("· ·") {
        s = s.replace("· ·", "·");
    }
    let trimmed = s
        .trim()
        .trim_matches(|c: char| matches!(c, '·' | '-' | '|' | '/'))
        .trim();
    trimmed.to_string()
}

/// Generates a formatted track name from `config` for a single track, or `None` if skipped.
pub fn format_track_name(
    track: &Track,
    op: Option<&TrackOperation>,
    config: &TrackAutoNamerConfig,
) -> Option<String> {
    let template = match track.kind {
        TrackKind::Audio if config.apply_audio => &config.audio_template,
        TrackKind::Subtitle if config.apply_subtitles => &config.subtitle_template,
        TrackKind::Video if config.apply_video => &config.video_template,
        _ => return None,
    };
    if template.trim().is_empty() {
        return None;
    }

    let current_title = op
        .and_then(|o| o.override_title.as_deref())
        .or(track.title.as_deref())
        .unwrap_or("")
        .trim();
    if config.only_unnamed && !current_title.is_empty() {
        return None;
    }

    let raw_lang = op
        .and_then(|o| o.override_language.as_deref())
        .or(track.language.as_deref())
        .unwrap_or("und");
    let bcp47 = normalize_bcp47_tag(raw_lang);
    let lang_native = lang_display_native(&bcp47);
    let lang_en = lang_display_english(&bcp47);

    let eff_forced = op.and_then(|o| o.set_forced).unwrap_or(track.is_forced);
    let eff_flags = match op {
        Some(o) => TrackFlagsRfc9559 {
            commentary: o.set_flags.commentary.unwrap_or(track.flags.commentary),
            hearing_impaired: o
                .set_flags
                .hearing_impaired
                .unwrap_or(track.flags.hearing_impaired),
            visual_impaired: o
                .set_flags
                .visual_impaired
                .unwrap_or(track.flags.visual_impaired),
            text_descriptions: o
                .set_flags
                .text_descriptions
                .unwrap_or(track.flags.text_descriptions),
            original: o.set_flags.original.unwrap_or(track.flags.original),
            enabled: o.set_flags.enabled.unwrap_or(track.flags.enabled),
        },
        None => track.flags,
    };

    let (channels, atmos, res, hdr) = match &track.details {
        TrackDetails::Audio(a) => {
            let atmos_tag = if a.has_atmos {
                "Atmos"
            } else if a.has_dts_x {
                "DTS:X"
            } else {
                ""
            };
            (format_channels(a.channels), atmos_tag, String::new(), String::new())
        }
        TrackDetails::Video(v) => (
            String::new(),
            "",
            format_resolution(v.width, v.height),
            format_hdr_label(track),
        ),
        _ => (String::new(), "", String::new(), String::new()),
    };

    let bitrate = track
        .bitrate_bps
        .filter(|&b| b > 0)
        .map(|b| {
            if b >= 1_000_000 {
                format!("{:.1} Mbps", b as f64 / 1_000_000.0)
            } else {
                format!("{} kbps", b / 1000)
            }
        })
        .unwrap_or_default();

    let rendered = template
        .replace("{lang}", lang_native)
        .replace("{lang_en}", lang_en)
        .replace("{lang_code}", if bcp47 == "und" { "" } else { &bcp47 })
        .replace("{codec}", &format_short_codec(track))
        .replace("{channels}", &channels)
        .replace("{atmos}", atmos)
        .replace("{bitrate}", &bitrate)
        .replace("{flags}", &effective_flags_label(eff_forced, eff_flags))
        .replace("{res}", &res)
        .replace("{hdr}", &hdr);

    let clean = cleanup_rendered_name(&rendered);
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Applies canonical BCP 47 normalization and/or track auto-naming to a `JobSpec` (used by Batch).
pub fn apply_autonamer_to_job_spec(
    spec: &mut JobSpec,
    graphs: &[MediaGraph],
    config: Option<&TrackAutoNamerConfig>,
    normalize_bcp47: bool,
) {
    for op in &mut spec.track_ops {
        if matches!(op.action, nexusmuxer_protocol::TrackAction::Drop) {
            continue;
        }
        let Some(graph) = graphs.get(op.source_input_index) else {
            continue;
        };
        let Some(track) = graph.tracks.iter().find(|t| t.index == op.source_track_index) else {
            continue;
        };
        if normalize_bcp47 && !matches!(track.kind, TrackKind::Attachment | TrackKind::Chapters) {
            let current = op
                .override_language
                .as_deref()
                .or(track.language.as_deref());
            if let Some(raw) = current {
                let norm = normalize_bcp47_tag(raw);
                if !norm.is_empty() && norm != "und" {
                    op.override_language = Some(norm);
                }
            }
        }
        if let Some(cfg) = config {
            if let Some(name) = format_track_name(track, Some(op), cfg) {
                op.override_title = Some(name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexusmuxer_protocol::{AudioTrackDetails, SubtitleFormat, SubtitleTrackDetails};

    #[test]
    fn normalizes_bcp47_and_converts_back_to_iso639_2() {
        assert_eq!(normalize_bcp47_tag("ita"), "it");
        assert_eq!(normalize_bcp47_tag("es-419"), "es-419");
        assert_eq!(normalize_bcp47_tag("pt_br"), "pt-BR");
        assert_eq!(normalize_bcp47_tag("zh-hans"), "zh-Hans");
        assert_eq!(normalize_bcp47_tag("fre"), "fr");
        assert_eq!(bcp47_to_iso639_2("es-419"), "spa");
        assert_eq!(bcp47_to_iso639_2("pt-BR"), "por");
        assert_eq!(bcp47_to_iso639_2("it-IT"), "ita");
    }

    #[test]
    fn formats_audio_and_subtitle_names_cleanly() {
        let cfg = TrackAutoNamerConfig::default();
        let aud = Track {
            index: 1,
            container_track_id: Some(1),
            ffprobe_stream_index: Some(1),
            kind: TrackKind::Audio,
            codec_id: "A_TRUEHD".into(),
            codec_name: "MLP FBA 16-ch".into(),
            language: Some("ita".into()),
            title: None,
            is_default: true,
            is_forced: false,
            flags: TrackFlagsRfc9559::default(),
            delay_ms: 0,
            bitrate_bps: Some(4_500_000),
            details: TrackDetails::Audio(AudioTrackDetails {
                channels: 8,
                channel_layout: Some("7.1".into()),
                sample_rate_hz: Some(48000),
                is_lossless: true,
                has_atmos: true,
                has_dts_x: false,
                dialnorm_db: None,
            }),
            mediainfo_text: None,
        };
        assert_eq!(
            format_track_name(&aud, None, &cfg).as_deref(),
            Some("Italiano · TrueHD 7.1 Atmos")
        );

        let sub = Track {
            index: 2,
            container_track_id: Some(2),
            ffprobe_stream_index: Some(2),
            kind: TrackKind::Subtitle,
            codec_id: "S_HDMV/PGS".into(),
            codec_name: "PGS".into(),
            language: Some("es-419".into()),
            title: None,
            is_default: false,
            is_forced: true,
            flags: TrackFlagsRfc9559 {
                hearing_impaired: true,
                ..Default::default()
            },
            delay_ms: 0,
            bitrate_bps: None,
            details: TrackDetails::Subtitle(SubtitleTrackDetails {
                is_graphical: true,
                format: SubtitleFormat::Pgs,
            }),
            mediainfo_text: None,
        };
        assert_eq!(
            format_track_name(&sub, None, &cfg).as_deref(),
            Some("Español (Latinoamérica) (Forced, SDH)")
        );
    }
}
