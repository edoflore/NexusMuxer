import type { TranslateFn, TranslationKey } from "../i18n";
import type {
  AutoCropResult,
  ContainerFormat,
  DolbyVisionProfile,
  FelBakeEncoderBackend,
  GpuDeviceInfo,
  GpuVendor,
  HardwareCapabilities,
  NormalizedTrackAction,
  NormalizedTrackOperation,
  Rational,
  TargetVideoCodec,
  Track,
  VideoEncoderBackend,
} from "../types/ipc";

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes)) return "-";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes / 1024;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx++;
  }
  return `${value.toFixed(value >= 100 ? 1 : 2)} ${units[unitIdx]}`;
}

export function formatFps(fps: number | null | undefined): string {
  if (fps == null || !Number.isFinite(fps) || fps <= 0) return "-";
  return fps >= 100 ? `${fps.toFixed(0)} fps` : `${fps.toFixed(1)} fps`;
}

export function formatSpeed(speed: number | null | undefined): string {
  if (speed == null || !Number.isFinite(speed) || speed <= 0) return "-";
  return speed >= 10 ? `${speed.toFixed(1)}x` : `${speed.toFixed(2)}x`;
}

export function formatBitrateKbps(kbps: number | null | undefined): string {
  if (kbps == null || !Number.isFinite(kbps) || kbps <= 0) return "-";
  if (kbps >= 1000) return `${(kbps / 1000).toFixed(2)} Mbps`;
  return `${Math.round(kbps)} kbps`;
}

export function formatFinishClockTime(etaSeconds: number | null | undefined): string {
  if (etaSeconds == null || !Number.isFinite(etaSeconds) || etaSeconds <= 0) return "";
  const finish = new Date(Date.now() + etaSeconds * 1000);
  const hh = String(finish.getHours()).padStart(2, "0");
  const mm = String(finish.getMinutes()).padStart(2, "0");
  const sameDay = finish.toDateString() === new Date().toDateString();
  return sameDay ? `~${hh}:${mm}` : `~${hh}:${mm} (+1d)`;
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (ms == null || ms <= 0) return "-";
  const totalSec = Math.floor(ms / 1000);
  const hours = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  return `${String(hours).padStart(2, "0")}:${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

export function formatElapsedMs(ms: number | null | undefined, isRunning = false): string {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return "-";
  if (!isRunning && ms < 1000) {
    return `${(ms / 1000).toFixed(1)}s`;
  }
  const totalSec = Math.floor(ms / 1000);
  const hours = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  return `${String(hours).padStart(2, "0")}:${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

export function formatEta(seconds: number | null | undefined): string {
  if (seconds == null || seconds < 0) return "-";
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = Math.floor(seconds % 60);
  if (h > 0) return `${h}h ${m}m ${s}s`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

export function formatBitrate(bps: number | null | undefined): string {
  if (bps == null || bps <= 0) return "-";
  if (bps >= 1_000_000) return `${(bps / 1_000_000).toFixed(2)} Mbps`;
  return `${Math.round(bps / 1000)} kbps`;
}

export function formatRational(r: Rational | null | undefined): string {
  if (!r || r.den === 0) return "-";
  const fps = r.num / r.den;
  return `${fps.toFixed(3).replace(/\.000$/, "")} (${r.num}/${r.den})`;
}

export function formatContainerLabel(c: ContainerFormat, t?: TranslateFn): string {
  if (t) {
    const key = `container.${c}` as TranslationKey;
    const translated = t(key);
    if (translated !== key) return translated;
  }
  const map: Record<ContainerFormat, string> = {
    matroska: "Matroska (.mkv)",
    web_m: "WebM (.webm)",
    mp4: "MP4 (.mp4)",
    mov: "QuickTime (.mov)",
    mpeg_ts: "MPEG-TS (.ts)",
    m2ts: "Blu-ray M2TS (.m2ts)",
    avi: "AVI (.avi)",
    mpeg_ps: "MPEG-PS (.mpg)",
    bluray_playlist: "Blu-ray MPLS",
    raw_hevc: "Raw HEVC (.hevc)",
    raw_avc: "Raw H.264 (.h264)",
    raw_av1: "Raw AV1 (.ivf)",
    raw_audio: "Raw Audio",
    subtitle_file: "Subtitles",
    dolby_vision_rpu: "Dolby Vision RPU (.bin)",
    hdr10_plus_json: "HDR10+ JSON",
    chapters_file: "Chapters",
    attachment_file: "Attachment / Cover Art",
    unknown: "Unknown",
  };
  return map[c] ?? c;
}

export function containerExtension(c: ContainerFormat): string {
  switch (c) {
    case "matroska":
      return ".mkv";
    case "web_m":
      return ".webm";
    case "mp4":
      return ".mp4";
    case "mov":
      return ".mov";
    case "mpeg_ts":
      return ".ts";
    case "m2ts":
      return ".m2ts";
    default:
      return ".mkv";
  }
}

export function basename(fullPath: string): string {
  const normalized = fullPath.replace(/\//g, "\\");
  const idx = normalized.lastIndexOf("\\");
  return idx >= 0 ? normalized.slice(idx + 1) : normalized;
}

export function dirname(fullPath: string): string {
  const normalized = fullPath.replace(/\//g, "\\");
  const idx = normalized.lastIndexOf("\\");
  return idx >= 0 ? normalized.slice(0, idx) : "";
}

export function formatJobDisplayName(
  outputPath: string | null | undefined,
  fallbackJobId: string,
  displayName?: string | null
): string {
  if (displayName && displayName.trim()) {
    return displayName.trim();
  }
  const trimmed = outputPath?.trim().replace(/[\\/]+$/, "");
  if (trimmed) {
    const name = basename(trimmed);
    if (name) return name;
  }
  return fallbackJobId;
}

export function suggestMuxOutputPath(
  firstInputPath: string,
  container: ContainerFormat
): string {
  const dir = dirname(firstInputPath);
  const file = basename(firstInputPath);
  const dot = file.lastIndexOf(".");
  const stem = dot > 0 ? file.slice(0, dot) : file;
  const ext = containerExtension(container);
  const suffix = stem.endsWith("_muxed") ? "" : "_muxed";
  return dir ? `${dir}\\${stem}${suffix}${ext}` : `${stem}${suffix}${ext}`;
}

const KNOWN_CONTAINER_EXTENSIONS = new Set([
  ".mkv",
  ".mp4",
  ".m4v",
  ".mov",
  ".ts",
  ".m2ts",
  ".mts",
  ".webm",
  ".avi",
  ".mpg",
  ".mpeg",
  ".iso",
  ".flv",
  ".wmv",
  ".ogv",
  ".mka",
  ".m4a",
]);

export function replaceOutputExtension(
  currentPath: string,
  container: ContainerFormat
): string {
  if (!currentPath.trim()) return currentPath;
  const ext = containerExtension(container);
  const lastSlash = Math.max(currentPath.lastIndexOf("\\"), currentPath.lastIndexOf("/"));
  const lastDot = currentPath.lastIndexOf(".");
  if (lastDot > lastSlash) {
    const existingExt = currentPath.slice(lastDot).toLowerCase();
    if (KNOWN_CONTAINER_EXTENSIONS.has(existingExt)) {
      return `${currentPath.slice(0, lastDot)}${ext}`;
    }
  }
  return `${currentPath}${ext}`;
}

export function suggestDemuxDir(firstInputPath: string): string {
  const dir = dirname(firstInputPath);
  const file = basename(firstInputPath);
  const dot = file.lastIndexOf(".");
  const stem = dot > 0 ? file.slice(0, dot) : file;
  return dir ? `${dir}\\${stem}_demux` : `${stem}_demux`;
}

export function suggestDemuxTargetDir(firstInputPath: string, createFolder: boolean): string {
  return createFolder ? suggestDemuxDir(firstInputPath) : dirname(firstInputPath);
}

export function formatDvProfile(p: DolbyVisionProfile): string {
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
  return `DV P${p.other}`;
}

export interface TrackBadge {
  label: string;
  tone: "dv" | "hdr10plus" | "hdr" | "atmos" | "dts" | "warn" | "info";
}

export function getTrackBadges(track: Track, t?: TranslateFn): TrackBadge[] {
  const badges: TrackBadge[] = [];
  if (track.details.type === "video") {
    const { width, height, bit_depth, hdr } = track.details;
    if (width && height) {
      badges.push({ label: `${width}x${height}`, tone: "info" });
    }
    if (bit_depth) {
      badges.push({ label: `${bit_depth}-bit`, tone: "info" });
    }
    if (hdr.dolby_vision) {
      const dv = hdr.dolby_vision;
      const el =
        dv.enhancement_layer && dv.enhancement_layer !== "unknown"
          ? ` ${dv.enhancement_layer.toUpperCase()}`
          : "";
      badges.push({
        label: `${formatDvProfile(dv.profile)}${el}`,
        tone: dv.profile === "profile7" ? "warn" : "dv",
      });
    }
    if (hdr.has_hdr10_plus) {
      badges.push({ label: "HDR10+", tone: "hdr10plus" });
    } else if (hdr.is_hdr10) {
      badges.push({ label: "HDR10", tone: "hdr" });
    } else if (hdr.is_hlg) {
      badges.push({ label: "HLG", tone: "hdr" });
    }
  } else if (track.details.type === "audio") {
    const a = track.details;
    const ch =
      a.channels === 8
        ? "7.1"
        : a.channels === 6
          ? "5.1"
          : a.channels === 2
            ? "2.0"
            : `${a.channels}ch`;
    badges.push({ label: ch, tone: "info" });
    if (a.has_atmos) badges.push({ label: "Atmos", tone: "atmos" });
    if (a.has_dts_x) badges.push({ label: "DTS:X", tone: "dts" });
    if (a.is_lossless) badges.push({ label: "Lossless", tone: "hdr" });
  } else if (track.details.type === "subtitle") {
    badges.push({
      label: track.details.is_graphical
        ? (t ? t("badge.graphical") : "Graphical")
        : (t ? t("badge.text") : "Text"),
      tone: track.details.is_graphical ? "warn" : "info",
    });
  } else if (track.details.type === "chapters") {
    badges.push({
      label: t
        ? t("chapters.countBadge", { count: track.details.count })
        : `${track.details.count} chapters`,
      tone: "hdr",
    });
    if (track.details.format) {
      badges.push({ label: track.details.format, tone: "info" });
    }
  } else if (track.details.type === "attachment") {
    badges.push({
      label: track.details.is_cover_art
        ? (t ? t("trackKind.coverArt") : "Cover Art")
        : (t ? t("trackKind.attachment") : "Attachment"),
      tone: track.details.is_cover_art ? "hdr10plus" : "info",
    });
    if (track.details.width && track.details.height) {
      badges.push({
        label: `${track.details.width}x${track.details.height}`,
        tone: "info",
      });
    }
    if (track.details.size_bytes != null) {
      badges.push({
        label: formatBytes(track.details.size_bytes),
        tone: "info",
      });
    }
  }
  return badges;
}

export function getEffectiveFlagBadges(
  track: Track,
  op?: NormalizedTrackOperation
): Array<{ key: string; label: string; tone: TrackBadge["tone"] }> {
  if (track.kind === "attachment" || track.kind === "chapters") {
    return [];
  }
  const items: Array<{ key: string; label: string; tone: TrackBadge["tone"] }> = [];
  const effDefault = op?.set_default ?? track.is_default;
  const effForced = op?.set_forced ?? track.is_forced;
  const effFlags = {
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

  if (effDefault) items.push({ key: "def", label: "Default", tone: "hdr" });
  if (effForced) items.push({ key: "forced", label: "Forced", tone: "warn" });
  if (effFlags.commentary) items.push({ key: "comm", label: "Commentary", tone: "dts" });
  if (effFlags.hearing_impaired) items.push({ key: "sdh", label: "SDH", tone: "atmos" });
  if (effFlags.visual_impaired) items.push({ key: "ad", label: "AD", tone: "atmos" });
  if (effFlags.text_descriptions) items.push({ key: "desc", label: "Desc", tone: "info" });
  if (effFlags.original) items.push({ key: "orig", label: "Orig", tone: "dv" });
  if (!effFlags.enabled) items.push({ key: "dis", label: "Disabled", tone: "warn" });
  return items;
}

export function formatSubtitleTargetLabel(fmt: string): string {
  switch (fmt) {
    case "srt":
      return "SRT";
    case "ass":
      return "ASS";
    case "vob_sub":
      return "SUB/IDX";
    case "sup":
      return "SUP";
    case "web_vtt":
      return "VTT";
    default:
      return fmt.toUpperCase();
  }
}

export function formatActionSummary(
  action: NormalizedTrackAction,
  t?: TranslateFn,
  track?: Track
): string {
  switch (action.op) {
    case "copy":
      return t ? t("action.copy") : "Copy";
    case "drop":
      return t ? t("action.drop") : "Drop";
    case "extract_audio_core":
      return t ? t("action.extractAudioCore") : "Extract Core";
    case "ocr_subtitle": {
      const targetLabel = formatSubtitleTargetLabel(action.target_format);
      const srcGraphical =
        track?.details.type === "subtitle" && track.details.is_graphical;
      const dstGraphical =
        action.target_format === "sup" || action.target_format === "vob_sub";
      return srcGraphical && !dstGraphical
        ? `OCR → ${targetLabel}`
        : `Convert → ${targetLabel}`;
    }
    case "transcode_audio": {
      const codec = action.target_codec.toUpperCase();
      const br = action.bitrate_kbps ? ` ${action.bitrate_kbps}k` : "";
      const sox = action.speed_conversion ? " + libsoxr" : "";
      return `Audio -> ${codec}${br}${sox}`;
    }
    case "transcode_video": {
      const isCpu = action.backend === "ffmpeg_cpu";
      const be = isCpu
        ? action.codec === "h264"
          ? "x264"
          : "x265"
        : formatBackendShortLabel(action.backend);
      const rcTag = isCpu
        ? "CRF"
        : action.backend === "qsv_enc_c" || action.backend === "ffmpeg_qsv"
          ? "ICQ"
          : action.backend === "vce_enc_c" || action.backend === "ffmpeg_amf"
            ? "CQP"
            : "QVBR";
      const rc =
        action.rate_control.type === "constant_quality"
          ? `${rcTag} ${action.rate_control.value}`
          : `${action.rate_control.kbps}k`;
      const fpsSuffix =
        action.target_fps && action.target_fps.den > 0
          ? (() => {
              const v = action.target_fps.num / action.target_fps.den;
              const txt = Number.isInteger(v) ? `${v}` : v.toFixed(3);
              return action.fps_mode === "change_duration"
                ? ` • ${txt} fps (speed)`
                : ` • ${txt} fps`;
            })()
          : "";
      return isCpu
        ? `${be} (${rc})${fpsSuffix}`
        : `${be} ${action.codec.toUpperCase()} (${rc})${fpsSuffix}`;
    }
    case "process_hdr":
      switch (action.mode) {
        case "convert_dv7_to81":
          return action.crop_rpu
            ? (t ? t("action.convertDv7To81Crop") : "DV P7 -> 8.1 (Crop L5)")
            : (t ? t("action.convertDv7To81") : "DV P7 -> 8.1");
        case "bake_dv7_fel_to81":
          return `Bake DV7 FEL -> 8.1 (${formatFelBackendLabel(action.backend)} Q=${action.quality})`;
        case "strip_dolby_vision_to_hdr10":
          return t ? t("action.stripDvToHdr10") : "Strip DV -> HDR10";
        case "strip_hdr10_plus":
          return t ? t("action.stripHdr10Plus") : "Strip HDR10+";
        case "convert_hdr10_plus_to_dv81":
          return t ? t("action.convertHdr10PlusToDv81") : "HDR10+ -> DV 8.1";
        case "inject_rpu":
          return t
            ? t("action.injectRpu", { index: action.rpu_input_index })
            : `Inject RPU (#${action.rpu_input_index})`;
        case "inject_hdr10_plus":
          return t
            ? t("action.injectHdr10Plus", { index: action.json_input_index })
            : `Inject HDR10+ (#${action.json_input_index})`;
        case "extract_rpu_only":
          return action.convert_to_81
            ? (t ? t("action.extractRpu81") : "Extract RPU 8.1")
            : (t ? t("action.extractRpu") : "Extract RPU");
        case "demux_dv_layers":
          return action.include_el
            ? (t ? t("action.demuxDvFull") : "Demux DV (BL+EL+RPU)")
            : (t ? t("action.demuxDvNoEl") : "Demux DV (BL+RPU)");
        case "advanced": {
          const parts: string[] = [];
          const dv = action.dolby_vision;
          const h10p = action.hdr10_plus;
          if (dv && dv.dv_op !== "keep") {
            switch (dv.dv_op) {
              case "strip":
                parts.push(t ? t("action.stripDvShort") : "Strip DV");
                break;
              case "convert_profile": {
                const prof = dv.target_profile ?? "profile81_lossless";
                if (prof === "profile81_lossless") {
                  parts.push(
                    dv.crop_rpu
                      ? (t ? t("action.convertDv7To81Crop") : "DV P7 -> 8.1 (Crop L5)")
                      : (t ? t("action.convertDv7To81") : "DV P7 -> 8.1")
                  );
                } else if (prof === "profile81_preserve_mapping") {
                  parts.push(t ? t("action.dvTo81Map") : "DV -> 8.1 (Keep Map)");
                } else if (prof === "profile7_mel") {
                  parts.push(t ? t("action.dvTo7Mel") : "DV -> P7 MEL");
                } else if (prof === "profile84_hlg") {
                  parts.push(t ? t("action.dvTo84Hlg") : "DV -> 8.4 HLG");
                }
                break;
              }
              case "bake_dv7_fel_to81":
                parts.push(
                  `Bake DV7 FEL -> 8.1 (${formatFelBackendLabel(dv.backend)} Q=${dv.quality})`
                );
                break;
              case "inject_rpu":
                parts.push(
                  t
                    ? t("action.injectRpu", { index: dv.rpu_input_index })
                    : `Inject RPU (#${dv.rpu_input_index})`
                );
                break;
              case "mux_external_el":
                parts.push(
                  t
                    ? t("action.muxExternalEl", { index: dv.el_input_index })
                    : `Mux EL (#${dv.el_input_index}) -> P7`
                );
                break;
            }
          }
          if (h10p && h10p.hdr10p_op !== "keep") {
            switch (h10p.hdr10p_op) {
              case "strip":
                parts.push(t ? t("action.stripHdr10Plus") : "Strip HDR10+");
                break;
              case "inject_json":
                parts.push(
                  t
                    ? t("action.injectHdr10Plus", { index: h10p.json_input_index })
                    : `Inject HDR10+ (#${h10p.json_input_index})`
                );
                break;
              case "convert_to_dv81":
                parts.push(
                  h10p.drop_hdr10_plus_after
                    ? (t ? t("action.hdr10pToDv81Drop") : "HDR10+ -> DV 8.1 (Drop H10+)")
                    : (t ? t("action.convertHdr10PlusToDv81") : "HDR10+ -> DV 8.1")
                );
                break;
            }
          }
          return parts.length > 0
            ? parts.join(" + ")
            : (t ? t("action.advancedNoop") : "DV/HDR: Keep");
        }
      }
  }
}

export function extractErrorMessage(err: unknown, fallback = "Unexpected error"): string {
  if (typeof err === "string") return err;
  if (err && typeof err === "object") {
    const rec = err as Record<string, unknown>;
    if (typeof rec.message === "string") return rec.message;
  }
  return fallback;
}

export function isCpuBackend(backend: VideoEncoderBackend): boolean {
  return backend === "ffmpeg_cpu";
}

export function getVendorForBackend(backend: VideoEncoderBackend): GpuVendor | null {
  switch (backend) {
    case "nv_enc_c":
    case "ffmpeg_nvenc":
      return "nvidia";
    case "qsv_enc_c":
    case "ffmpeg_qsv":
      return "intel";
    case "vce_enc_c":
    case "ffmpeg_amf":
      return "amd";
    case "ffmpeg_cpu":
      return null;
  }
}

export function getDefaultPresetForBackend(backend: VideoEncoderBackend): string {
  switch (backend) {
    case "nv_enc_c":
      return "P6";
    case "ffmpeg_nvenc":
      return "p6";
    case "qsv_enc_c":
      return "higher";
    case "ffmpeg_qsv":
      return "slow";
    case "vce_enc_c":
      return "slow";
    case "ffmpeg_amf":
      return "quality";
    case "ffmpeg_cpu":
      return "slow";
  }
}

export function getPresetsForBackend(backend: VideoEncoderBackend): string[] {
  switch (backend) {
    case "nv_enc_c":
      return ["P1", "P2", "P3", "P4", "P5", "P6", "P7"];
    case "ffmpeg_nvenc":
      return ["p1", "p2", "p3", "p4", "p5", "p6", "p7"];
    case "qsv_enc_c":
      return ["fastest", "faster", "fast", "balanced", "high", "higher", "best"];
    case "ffmpeg_qsv":
      return ["veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"];
    case "vce_enc_c":
      return ["fast", "balanced", "slow", "slower"];
    case "ffmpeg_amf":
      return ["speed", "balanced", "quality", "high_quality"];
    case "ffmpeg_cpu":
      return ["veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"];
  }
}

export interface AvailableVideoBackendGroups {
  nvidia: { nvencc: boolean; ffmpegNvenc: boolean };
  intel: { qsvencc: boolean; ffmpegQsv: boolean };
  amd: { vceencc: boolean; ffmpegAmf: boolean };
}

export function getAvailableVideoBackendGroups(
  hw: HardwareCapabilities | null | undefined,
  currentBackend?: VideoEncoderBackend | null
): AvailableVideoBackendGroups {
  return {
    nvidia: {
      nvencc: Boolean(hw?.nvencc_available) || currentBackend === "nv_enc_c",
      ffmpegNvenc: isFfmpegNvencAvailable(hw) || currentBackend === "ffmpeg_nvenc",
    },
    intel: {
      qsvencc: Boolean(hw?.qsvencc_available) || currentBackend === "qsv_enc_c",
      ffmpegQsv: Boolean(hw?.qsv_available) || currentBackend === "ffmpeg_qsv",
    },
    amd: {
      vceencc: Boolean(hw?.vceencc_available) || currentBackend === "vce_enc_c",
      ffmpegAmf: Boolean(hw?.amf_available) || currentBackend === "ffmpeg_amf",
    },
  };
}

export function getAvailableFelBakeBackends(
  hw: HardwareCapabilities | null | undefined,
  currentBackend?: FelBakeEncoderBackend | null
): { nvidia: boolean; intel: boolean; amd: boolean } {
  return {
    nvidia: Boolean(hw?.nvencc_available) || currentBackend === "nv_enc_c",
    intel: Boolean(hw?.qsvencc_available) || currentBackend === "qsv_enc_c",
    amd: Boolean(hw?.vceencc_available) || currentBackend === "vce_enc_c",
  };
}

export function isFfmpegNvencAvailable(
  hw: HardwareCapabilities | null | undefined
): boolean {
  if (!hw) return false;
  return hw.ffmpeg_nvenc_available ?? hw.nvenc_available;
}

function gcdInt(a: number, b: number): number {
  let x = Math.abs(Math.trunc(a));
  let y = Math.abs(Math.trunc(b));
  while (y !== 0) {
    const t = x % y;
    x = y;
    y = t;
  }
  return x || 1;
}

/**
 * Parses a user-entered custom FPS string (decimal like "48", "23.976", "12,5"
 * or rational like "24000/1001") into a normalized `Rational` in [1, 240] fps.
 */
export function parseCustomFpsInput(raw: string): { num: number; den: number } | null {
  const cleaned = raw.trim().replace(",", ".");
  if (!cleaned) return null;

  if (cleaned.includes("/")) {
    const parts = cleaned.split("/");
    if (parts.length !== 2) return null;
    const num = Number(parts[0].trim());
    const den = Number(parts[1].trim());
    if (!Number.isInteger(num) || !Number.isInteger(den) || num <= 0 || den <= 0) {
      return null;
    }
    const fps = num / den;
    if (!Number.isFinite(fps) || fps < 1 || fps > 240) return null;
    const g = gcdInt(num, den);
    return { num: num / g, den: den / g };
  }

  const val = Number(cleaned);
  if (!Number.isFinite(val) || val < 1 || val > 240) return null;

  // Snap common NTSC drop-frame decimals to exact rationals.
  const ntscTable: Array<[number, { num: number; den: number }]> = [
    [23.976, { num: 24000, den: 1001 }],
    [29.97, { num: 30000, den: 1001 }],
    [59.94, { num: 60000, den: 1001 }],
    [119.88, { num: 120000, den: 1001 }],
  ];
  for (const [approx, exact] of ntscTable) {
    if (Math.abs(val - approx) < 0.0006) {
      return exact;
    }
  }

  const scaled = Math.round(val * 1000);
  if (scaled <= 0) return null;
  const g = gcdInt(scaled, 1000);
  return { num: scaled / g, den: 1000 / g };
}

function vendorEncoderBackend(
  hw: HardwareCapabilities,
  vendor: GpuVendor,
  standaloneOnly: boolean
): VideoEncoderBackend | null {
  if (vendor === "nvidia") {
    if (hw.nvencc_available) return "nv_enc_c";
    if (!standaloneOnly && isFfmpegNvencAvailable(hw)) return "ffmpeg_nvenc";
  } else if (vendor === "intel") {
    if (hw.qsvencc_available) return "qsv_enc_c";
    if (!standaloneOnly && hw.qsv_available) return "ffmpeg_qsv";
  } else if (vendor === "amd") {
    if (hw.vceencc_available) return "vce_enc_c";
    if (!standaloneOnly && hw.amf_available) return "ffmpeg_amf";
  }
  return null;
}

export function gpuSupportsCodecEncode(
  gpu: GpuDeviceInfo,
  codec: TargetVideoCodec,
  bitDepth: number
): boolean {
  switch (codec) {
    case "h264":
      return gpu.supports_h264 && bitDepth <= 8;
    case "hevc":
      return gpu.supports_hevc && (bitDepth <= 8 || gpu.supports_hevc_10bit);
    case "av1":
      return gpu.supports_av1;
  }
}

/**
 * Selects the best GPU encoder backend and vendor-native device ID for the
 * requested codec, bit depth, and dynamic HDR requirement (DV/HDR10+), mirroring
 * Rust's `HardwareCapabilities::preferred_encoder_for`.
 */
export function getPreferredEncoderForWorkload(
  hw: HardwareCapabilities | null | undefined,
  codec: TargetVideoCodec,
  bitDepth: number,
  requireDynamicHdr: boolean
): { backend: VideoEncoderBackend; gpuDeviceId: number | null } {
  if (hw) {
    const gpus = hw.gpus ?? [];
    for (const gpu of gpus) {
      if (!gpuSupportsCodecEncode(gpu, codec, bitDepth)) continue;
      if (requireDynamicHdr && !gpu.supports_dynamic_hdr_encode) continue;
      const be = vendorEncoderBackend(hw, gpu.vendor ?? "nvidia", true);
      if (be) {
        return { backend: be, gpuDeviceId: gpu.device_id };
      }
    }
    for (const gpu of gpus) {
      if (!gpuSupportsCodecEncode(gpu, codec, bitDepth)) continue;
      const be = vendorEncoderBackend(hw, gpu.vendor ?? "nvidia", false);
      if (be) {
        return { backend: be, gpuDeviceId: gpu.device_id };
      }
    }
    return { backend: getPreferredEncoderBackend(hw), gpuDeviceId: null };
  }
  return { backend: "nv_enc_c", gpuDeviceId: null };
}

export function getPreferredEncoderBackend(
  hw: HardwareCapabilities | null | undefined
): VideoEncoderBackend {
  if (hw) {
    for (const gpu of hw.gpus ?? []) {
      const be = vendorEncoderBackend(hw, gpu.vendor ?? "nvidia", false);
      if (be) return be;
    }
    if (hw.nvencc_available) return "nv_enc_c";
    if (hw.qsvencc_available) return "qsv_enc_c";
    if (hw.vceencc_available) return "vce_enc_c";
    if (isFfmpegNvencAvailable(hw)) return "ffmpeg_nvenc";
    if (hw.qsv_available) return "ffmpeg_qsv";
    if (hw.amf_available) return "ffmpeg_amf";
    return "ffmpeg_cpu";
  }
  return "ffmpeg_cpu";
}

export function formatBackendShortLabel(backend: VideoEncoderBackend): string {
  switch (backend) {
    case "nv_enc_c":
      return "NVEncC";
    case "ffmpeg_nvenc":
      return "FFmpeg NVENC";
    case "qsv_enc_c":
      return "QSVEncC";
    case "ffmpeg_qsv":
      return "FFmpeg QSV";
    case "vce_enc_c":
      return "VCEEncC";
    case "ffmpeg_amf":
      return "FFmpeg AMF";
    case "ffmpeg_cpu":
      return "CPU";
  }
}

export function formatFelBackendLabel(backend: FelBakeEncoderBackend): string {
  switch (backend) {
    case "nv_enc_c":
      return "NVEncC64";
    case "qsv_enc_c":
      return "QSVEncC64";
    case "vce_enc_c":
      return "VCEEncC64";
    case "x265":
      return "x265";
  }
}

export function getDefaultFelBakePreset(backend: FelBakeEncoderBackend): string {
  switch (backend) {
    case "nv_enc_c":
      return "P6";
    case "qsv_enc_c":
      return "higher";
    case "vce_enc_c":
      return "slow";
    case "x265":
      return "slow";
  }
}

export function getFelBakePresets(backend: FelBakeEncoderBackend): string[] {
  switch (backend) {
    case "nv_enc_c":
      return ["P1", "P2", "P3", "P4", "P5", "P6", "P7"];
    case "qsv_enc_c":
      return ["fastest", "faster", "fast", "balanced", "high", "higher", "best"];
    case "vce_enc_c":
      return ["fast", "balanced", "slow", "slower"];
    case "x265":
      return ["fast", "medium", "slow", "slower", "veryslow"];
  }
}

export function getPreferredFelBakeBackend(
  hw: HardwareCapabilities | null | undefined
): { backend: FelBakeEncoderBackend; gpuDeviceId: number | null } {
  if (hw) {
    if (hw.nvencc_available) {
      const gpu = hw.gpus?.find((g) => g.vendor === "nvidia");
      return { backend: "nv_enc_c", gpuDeviceId: gpu?.device_id ?? null };
    }
    if (hw.qsvencc_available) {
      const gpu = hw.gpus?.find((g) => g.vendor === "intel");
      return { backend: "qsv_enc_c", gpuDeviceId: gpu?.device_id ?? null };
    }
    if (hw.vceencc_available) {
      const gpu = hw.gpus?.find((g) => g.vendor === "amd");
      return { backend: "vce_enc_c", gpuDeviceId: gpu?.device_id ?? null };
    }
    return { backend: "x265", gpuDeviceId: null };
  }
  return { backend: "nv_enc_c", gpuDeviceId: null };
}

export function formatCropHwaccelLabel(crop: AutoCropResult): string {
  switch ((crop.hwaccel_used ?? "").toLowerCase()) {
    case "cuda":
      return "NVIDIA NVDEC (CUDA)";
    case "d3d11va":
      return "GPU Hardware (D3D11VA)";
    case "qsv":
      return "Intel QuickSync (QSV)";
    case "":
      return crop.used_cuda ? "NVIDIA NVDEC (CUDA)" : "CPU";
    default:
      return crop.hwaccel_used ?? "CPU";
  }
}

export function isExplorerPathUnreachable(err: unknown): boolean {
  if (err && typeof err === "object") {
    return (err as Record<string, unknown>).code === "PATH_UNREACHABLE";
  }
  return false;
}

export function makeUid(prefix = "id"): string {
  return `${prefix}_${Math.random().toString(36).slice(2, 9)}_${Date.now().toString(36)}`;
}

export function getMaxCpuParallelism(
  hardware?: HardwareCapabilities | null
): number {
  if (hardware?.cpu_logical_cores && hardware.cpu_logical_cores > 0) {
    return hardware.cpu_logical_cores;
  }
  const navCores =
    typeof navigator !== "undefined" ? navigator.hardwareConcurrency || 4 : 4;
  return Math.max(1, navCores);
}

export function hasHardwareGpu(
  hardware?: HardwareCapabilities | null
): boolean {
  if (!hardware) return false;
  return Boolean(
    hardware.gpus.length > 0 ||
    hardware.nvenc_available ||
    hardware.nvencc_available ||
    hardware.ffmpeg_nvenc_available ||
    hardware.qsv_available ||
    hardware.amf_available
  );
}

export function getMaxGpuParallelism(
  hardware?: HardwareCapabilities | null
): number {
  if (!hardware) return 4;
  if (!hasHardwareGpu(hardware)) return 0;
  return Math.max(
    1,
    hardware.max_supported_gpu_jobs || hardware.recommended_max_gpu_jobs || 1
  );
}

export function recommendedCpuParallelism(
  hardware?: HardwareCapabilities | null
): number {
  const cores = getMaxCpuParallelism(hardware);
  return Math.max(1, Math.min(cores, Math.max(2, Math.min(4, Math.floor(cores / 2)))));
}

/**
 * Returns true only when an audio track carries an extractable core substream
 * (extended DTS such as DTS-HD MA / HRA / DTS:X / DTS-ES for `dca_core`,
 * or Dolby TrueHD with Atmos/extension substream for `truehd_core`).
 */
export function hasExtractableAudioCore(track: Track): boolean {
  if (track.kind !== "audio" || track.details.type !== "audio") {
    return false;
  }
  const codecText = `${track.codec_id} ${track.codec_name}`.toLowerCase();
  const miFormatLines: string[] = [];
  if (track.mediainfo_text) {
    for (const rawLine of track.mediainfo_text.split(/\r?\n/)) {
      const colonIdx = rawLine.indexOf(":");
      if (colonIdx <= 0) continue;
      const key = rawLine.slice(0, colonIdx).trim().toLowerCase();
      if (key.startsWith("format") || key === "commercial name" || key.startsWith("codec id")) {
        miFormatLines.push(rawLine.slice(colonIdx + 1).trim());
      }
    }
  }
  const formatText = `${codecText} ${miFormatLines.join(" ").toLowerCase()}`;

  if (codecText.includes("dts") || codecText.includes("dca")) {
    if (/\b(express|lbr)\b/i.test(formatText)) {
      return false;
    }
    return (
      track.details.is_lossless ||
      track.details.has_dts_x ||
      /\b(dts[- ]?hd|dtshd|dts:x|master audio|high resolution|hra|xll|xbr|x96|xch|xxch|96\/24|dts[- ]?es|es\s+(?:discrete|matrix))\b/i.test(
        formatText
      )
    );
  }

  if (codecText.includes("truehd") || codecText.includes("mlp")) {
    return track.details.has_atmos || /\b(atmos|16-ch)\b/i.test(formatText);
  }

  return false;
}

export interface VideoQualityRange {
  min: number;
  max: number;
  step: number;
  integerOnly: boolean;
  defaultValue: number;
}

/**
 * Valid constant-quality range for a given video encoder backend and codec.
 * Mirrors Rust's `VideoEncoderBackend::quality_range` / `VideoQualityRange::auto_for_codec`.
 */
export function getVideoQualityRange(
  backend: VideoEncoderBackend | null | undefined,
  codec: TargetVideoCodec
): VideoQualityRange {
  switch (backend) {
    case "nv_enc_c":
    case "ffmpeg_nvenc":
      return {
        min: 0,
        max: codec === "av1" ? 63 : 51,
        step: 0.5,
        integerOnly: false,
        defaultValue: 20,
      };
    case "ffmpeg_cpu":
      return {
        min: 0,
        max: 51,
        step: 0.5,
        integerOnly: false,
        defaultValue: 20,
      };
    case "qsv_enc_c":
    case "ffmpeg_qsv":
      return {
        min: 1,
        max: 51,
        step: 1,
        integerOnly: true,
        defaultValue: 20,
      };
    case "vce_enc_c":
    case "ffmpeg_amf":
      return {
        min: 1,
        max: codec === "av1" ? 255 : 51,
        step: 1,
        integerOnly: true,
        defaultValue: 20,
      };
    case null:
    case undefined:
      return {
        min: 0,
        max: codec === "av1" ? 63 : 51,
        step: 0.5,
        integerOnly: false,
        defaultValue: 20,
      };
  }
}

/**
 * Valid constant-quality range for DV Profile 7 FEL baking (always 10-bit HEVC).
 * Mirrors Rust's `FelBakeEncoderBackend::quality_range` / `VideoQualityRange::auto_for_fel_bake`.
 */
export function getFelQualityRange(
  backend: FelBakeEncoderBackend | null | undefined
): VideoQualityRange {
  if (backend === "qsv_enc_c" || backend === "vce_enc_c") {
    return {
      min: 1,
      max: 51,
      step: 1,
      integerOnly: true,
      defaultValue: 18,
    };
  }
  return {
    min: 0,
    max: 51,
    step: 0.5,
    integerOnly: false,
    defaultValue: 18,
  };
}

export function clampQualityToRange(value: number, range: VideoQualityRange): number {
  if (!Number.isFinite(value)) {
    return range.defaultValue;
  }
  const clamped = Math.min(range.max, Math.max(range.min, value));
  if (range.integerOnly) {
    return Math.min(range.max, Math.max(range.min, Math.round(clamped)));
  }
  return clamped;
}

/**
 * Inserts ` (min–max)` before a trailing colon (` :`, `:`, or `：`), or appends it otherwise.
 */
export function withRangeLabel(label: string, min: number, max: number): string {
  const trimmed = label.trimEnd();
  const suffix = `(${min}–${max})`;
  const match = /(\s*[:：])$/.exec(trimmed);
  if (match) {
    const base = trimmed.slice(0, match.index).trimEnd();
    return `${base} ${suffix}${match[1]}`;
  }
  return `${trimmed} ${suffix}`;
}
