use nexusmuxer_adapters::ffprobe::{self, FfprobeOutput, FfprobeStream};
use nexusmuxer_adapters::mediainfo::{self, MediaInfoOutput, MediaInfoTextSections, MediaInfoTrack};
use nexusmuxer_adapters::mkvmerge::{self, MkvIdentifyOutput, MkvTrack};
use nexusmuxer_protocol::{
    AttachmentTrackDetails, AudioTrackDetails, Chapter, ChapterTrackDetails, ContainerFormat,
    DolbyVisionInfo, DolbyVisionProfile, EnhancementLayerType, HdrInfo, MediaGraph, Rational,
    SubtitleFormat, SubtitleTrackDetails, ToolKind, Track, TrackDetails, TrackFlagsRfc9559,
    TrackKind, VideoTrackDetails,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::UNIX_EPOCH;
use thiserror::Error;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{debug, warn};

const MAX_GRAPH_CACHE_ENTRIES: usize = 128;

#[derive(Debug, Clone)]
struct CachedGraphEntry {
    file_size_bytes: u64,
    mtime_nanos: u128,
    graph: MediaGraph,
}

/// In-memory cache of `MediaGraph` instances keyed by path and automatically
/// invalidated when the file size or `mtime` changes.
#[derive(Debug, Default)]
pub struct MediaGraphCache {
    entries: RwLock<HashMap<PathBuf, CachedGraphEntry>>,
}

impl MediaGraphCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, path: &Path, file_size_bytes: u64, mtime_nanos: u128) -> Option<MediaGraph> {
        let guard = self.entries.read().ok()?;
        let entry = guard.get(path)?;
        if entry.file_size_bytes == file_size_bytes && entry.mtime_nanos == mtime_nanos {
            Some(entry.graph.clone())
        } else {
            None
        }
    }

    pub fn insert(&self, path: PathBuf, file_size_bytes: u64, mtime_nanos: u128, graph: MediaGraph) {
        if let Ok(mut guard) = self.entries.write() {
            if guard.len() >= MAX_GRAPH_CACHE_ENTRIES && !guard.contains_key(&path) {
                if let Some(evict_key) = guard.keys().next().cloned() {
                    guard.remove(&evict_key);
                }
            }
            guard.insert(
                path,
                CachedGraphEntry {
                    file_size_bytes,
                    mtime_nanos,
                    graph,
                },
            );
        }
    }

    /// Removes any cached entry matching `path` (case-insensitive on Windows).
    pub fn invalidate(&self, path: &Path) {
        if let Ok(mut guard) = self.entries.write() {
            guard.remove(path);
            let target_key = path.to_string_lossy().to_ascii_lowercase();
            guard.retain(|k, _| k.to_string_lossy().to_ascii_lowercase() != target_key);
        }
    }
}

fn metadata_fingerprint(meta: &std::fs::Metadata) -> (u64, u128) {
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (size, mtime)
}

#[derive(Debug, Error)]
pub enum InspectError {
    #[error("File does not exist or is inaccessible: {0}")]
    FileNotFound(PathBuf),

    #[error("No inspection tool available (ffprobe and MediaInfo are missing)")]
    NoProberAvailable,

    #[error("Failed to inspect file: {0}")]
    ProbeFailed(String),
}

#[derive(Clone)]
pub struct MediaInspector {
    tool_paths: HashMap<ToolKind, PathBuf>,
}

impl MediaInspector {
    pub fn new(tool_paths: HashMap<ToolKind, PathBuf>) -> Self {
        Self { tool_paths }
    }

    /// Inspects a file using `MediaGraphCache` (invalidates on file size or mtime change).
    pub async fn inspect_cached(
        &self,
        path: &Path,
        cache: &MediaGraphCache,
    ) -> Result<MediaGraph, InspectError> {
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|_| InspectError::FileNotFound(path.to_path_buf()))?;
        let (size, mtime) = metadata_fingerprint(&meta);
        if let Some(cached) = cache.get(path, size, mtime) {
            return Ok(cached);
        }
        let graph = self.inspect(path).await?;
        cache.insert(path.to_path_buf(), size, mtime, graph.clone());
        Ok(graph)
    }

    /// Inspects multiple files in parallel while preserving the exact order of `paths`.
    pub async fn inspect_many(
        &self,
        paths: &[PathBuf],
        cache: Option<&MediaGraphCache>,
        max_concurrency: usize,
    ) -> Result<Vec<MediaGraph>, InspectError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if paths.len() == 1 {
            let g = match cache {
                Some(c) => self.inspect_cached(&paths[0], c).await?,
                None => self.inspect(&paths[0]).await?,
            };
            return Ok(vec![g]);
        }

        let mut results: Vec<Option<MediaGraph>> = vec![None; paths.len()];
        let mut to_probe: Vec<(usize, PathBuf, u64, u128)> = Vec::new();

        for (idx, p) in paths.iter().enumerate() {
            if let Some(c) = cache {
                let meta = tokio::fs::metadata(p)
                    .await
                    .map_err(|_| InspectError::FileNotFound(p.clone()))?;
                let (size, mtime) = metadata_fingerprint(&meta);
                if let Some(hit) = c.get(p, size, mtime) {
                    results[idx] = Some(hit);
                    continue;
                }
                to_probe.push((idx, p.clone(), size, mtime));
            } else {
                to_probe.push((idx, p.clone(), 0, 0));
            }
        }

        if !to_probe.is_empty() {
            let sem = Arc::new(Semaphore::new(max_concurrency.max(1)));
            let mut set = JoinSet::new();

            for (idx, path, size, mtime) in to_probe {
                let sem = Arc::clone(&sem);
                let inspector = self.clone();
                set.spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let res = inspector.inspect(&path).await;
                    (idx, path, size, mtime, res)
                });
            }

            while let Some(joined) = set.join_next().await {
                let (idx, path, size, mtime, res) = joined
                    .map_err(|e| InspectError::ProbeFailed(format!("Inspect task failed: {e}")))?;
                let graph = res?;
                if let Some(c) = cache {
                    c.insert(path, size, mtime, graph.clone());
                }
                results[idx] = Some(graph);
            }
        }

        Ok(results.into_iter().flatten().collect())
    }

    /// Inspects a multimedia container or a standalone component
    /// (.hevc, .ac3, .srt, RPU.bin, hdr10plus.json, chapters.xml).
    pub async fn inspect(&self, path: &Path) -> Result<MediaGraph, InspectError> {
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|_| InspectError::FileNotFound(path.to_path_buf()))?;
        let file_size_bytes = meta.len();

        let ext_guess = classify_by_extension(path);

        // Direct handling of standalone metadata files (not readable by ffprobe/MediaInfo)
        if let Some(standalone_graph) =
            try_inspect_metadata_component(path, ext_guess, file_size_bytes).await
        {
            return Ok(standalone_graph);
        }

        let ffprobe_bin = self.tool_paths.get(&ToolKind::Ffprobe);
        let mediainfo_bin = self.tool_paths.get(&ToolKind::MediaInfoCli);
        let mkvmerge_bin = self.tool_paths.get(&ToolKind::MkvMerge);

        if ffprobe_bin.is_none() && mediainfo_bin.is_none() {
            return Err(InspectError::NoProberAvailable);
        }

        let run_mkvmerge = ext_guess.is_container();

        let ffprobe_fut = async {
            match ffprobe_bin {
                Some(bin) => Some(ffprobe::probe(bin, path).await),
                None => None,
            }
        };
        let mediainfo_fut = async {
            match mediainfo_bin {
                Some(bin) => Some(mediainfo::probe(bin, path).await),
                None => None,
            }
        };
        let mediainfo_text_fut = async {
            match mediainfo_bin {
                Some(bin) => Some(mediainfo::probe_text(bin, path).await),
                None => None,
            }
        };
        let mkvmerge_fut = async {
            if run_mkvmerge {
                match mkvmerge_bin {
                    Some(bin) => Some(mkvmerge::identify(bin, path).await),
                    None => None,
                }
            } else {
                None
            }
        };

        let (ff_res, mi_res, mi_text_res, mkv_res) =
            tokio::join!(ffprobe_fut, mediainfo_fut, mediainfo_text_fut, mkvmerge_fut);

        let mut warnings = Vec::new();

        let ff_data = match ff_res {
            Some(Ok(data)) => Some(data),
            Some(Err(e)) => {
                warn!("ffprobe failed on {}: {e}", path.display());
                warnings.push(format!("ffprobe: {e}"));
                None
            }
            None => {
                warnings.push("ffprobe unavailable: some stream indices will be missing".into());
                None
            }
        };

        let mi_data = match mi_res {
            Some(Ok(data)) => Some(data),
            Some(Err(e)) => {
                warn!("MediaInfo failed on {}: {e}", path.display());
                warnings.push(format!("MediaInfo: {e}"));
                None
            }
            None => {
                warnings.push(
                    "MediaInfo CLI unavailable: DV/HDR10+/Atmos detection limited".into(),
                );
                None
            }
        };

        let mi_text_data = match mi_text_res {
            Some(Ok(data)) => Some(data),
            Some(Err(e)) => {
                debug!("MediaInfo text probe failed on {}: {e}", path.display());
                None
            }
            None => None,
        };

        let mkv_data = match mkv_res {
            Some(Ok(data)) => {
                let recognized = data.container.as_ref().and_then(|c| c.recognized);
                let supported = data.container.as_ref().and_then(|c| c.supported);
                if recognized != Some(false) && supported != Some(false) {
                    Some(data)
                } else {
                    debug!(
                        "mkvmerge -J did not recognize or support {}: recognized={recognized:?}, supported={supported:?}",
                        path.display()
                    );
                    None
                }
            }
            Some(Err(e)) => {
                debug!("mkvmerge -J not applicable on {}: {e}", path.display());
                if matches!(ext_guess, ContainerFormat::Matroska | ContainerFormat::WebM) {
                    warnings.push(format!("mkvmerge -J: {e}"));
                }
                None
            }
            None => None,
        };

        if ff_data.is_none() && mi_data.is_none() {
            return Err(InspectError::ProbeFailed(warnings.join(" | ")));
        }

        Ok(merge_probe_results(
            path,
            ext_guess,
            file_size_bytes,
            ff_data.as_ref(),
            mi_data.as_ref(),
            mi_text_data.as_ref(),
            mkv_data.as_ref(),
            warnings,
        ))
    }
}

fn classify_by_extension(path: &Path) -> ContainerFormat {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some("mkv" | "mka" | "mks") => ContainerFormat::Matroska,
        Some("webm") => ContainerFormat::WebM,
        Some("mp4" | "m4v") => ContainerFormat::Mp4,
        Some("mov") => ContainerFormat::Mov,
        Some("ts") => ContainerFormat::MpegTs,
        Some("m2ts") => ContainerFormat::M2ts,
        Some("avi") => ContainerFormat::Avi,
        Some("mpg" | "mpeg" | "vob") => ContainerFormat::MpegPs,
        Some("mpls") => ContainerFormat::BlurayPlaylist,
        Some("hevc" | "h265" | "265") => ContainerFormat::RawHevc,
        Some("h264" | "264" | "avc") => ContainerFormat::RawAvc,
        Some("av1" | "obu" | "ivf") => ContainerFormat::RawAv1,
        Some(
            "ac3" | "eac3" | "ec3" | "dts" | "dtshd" | "thd" | "truehd" | "flac" | "wav" | "pcm"
            | "aac" | "m4a" | "opus" | "mp3" | "alac",
        ) => ContainerFormat::RawAudio,
        Some("srt" | "ass" | "ssa" | "sup" | "vtt" | "idx" | "sub" | "ttxt") => {
            ContainerFormat::SubtitleFile
        }
        Some("bin" | "rpu") => ContainerFormat::DolbyVisionRpu,
        Some("json") => ContainerFormat::Hdr10PlusJson,
        Some("xml") => ContainerFormat::ChaptersFile,
        Some("jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif" | "ttf" | "otf" | "woff" | "woff2") => {
            ContainerFormat::AttachmentFile
        }
        _ => ContainerFormat::Unknown,
    }
}

async fn try_inspect_metadata_component(
    path: &Path,
    ext_guess: ContainerFormat,
    file_size_bytes: u64,
) -> Option<MediaGraph> {
    match ext_guess {
        ContainerFormat::DolbyVisionRpu => Some(MediaGraph {
            path: path.to_path_buf(),
            container: ContainerFormat::DolbyVisionRpu,
            file_size_bytes,
            duration_ms: None,
            overall_bitrate_bps: None,
            title: None,
            tracks: Vec::new(),
            chapters: Vec::new(),
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        }),
        ContainerFormat::Hdr10PlusJson => {
            let mut warnings = Vec::new();
            if let Ok(text) = tokio::fs::read_to_string(path).await {
                match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(v) if v.get("SceneInfo").is_some() || v.get("JSONInfo").is_some() => {}
                    Ok(_) => warnings.push(
                        "Valid JSON file, but missing standard HDR10+ keys (SceneInfo/JSONInfo)"
                            .into(),
                    ),
                    Err(e) => warnings.push(format!("Invalid JSON: {e}")),
                }
            }
            Some(MediaGraph {
                path: path.to_path_buf(),
                container: ContainerFormat::Hdr10PlusJson,
                file_size_bytes,
                duration_ms: None,
                overall_bitrate_bps: None,
                title: None,
                tracks: Vec::new(),
                chapters: Vec::new(),
                attachments_count: 0,
                probe_warnings: warnings,
                mediainfo_general_text: None,
            })
        }
        ContainerFormat::ChaptersFile => {
            let content = tokio::fs::read_to_string(path).await.ok();
            let (chapters, format_label, codec_id, codec_name) = match content.as_deref() {
                Some(raw) if raw.contains("<ChapterAtom") || raw.contains("<Chapters") => (
                    parse_matroska_xml_chapters(raw),
                    "Matroska XML".to_string(),
                    "C_XML".to_string(),
                    "Matroska XML Chapters".to_string(),
                ),
                Some(raw) if contains_ogm_chapters(raw) => (
                    parse_ogm_chapters(raw),
                    "OGM Text".to_string(),
                    "C_OGM".to_string(),
                    "OGM Text Chapters".to_string(),
                ),
                _ => (
                    Vec::new(),
                    "Chapters File".to_string(),
                    "C_XML".to_string(),
                    "Chapters".to_string(),
                ),
            };
            let track = Track {
                index: 0,
                container_track_id: None,
                ffprobe_stream_index: None,
                kind: TrackKind::Chapters,
                codec_id,
                codec_name,
                language: chapters.first().and_then(|c| c.language.clone()),
                title: None,
                is_default: false,
                is_forced: false,
                flags: TrackFlagsRfc9559::default(),
                delay_ms: 0,
                bitrate_bps: None,
                details: TrackDetails::Chapters(ChapterTrackDetails {
                    count: chapters.len() as u32,
                    format: format_label,
                }),
                mediainfo_text: None,
            };
            Some(MediaGraph {
                path: path.to_path_buf(),
                container: ContainerFormat::ChaptersFile,
                file_size_bytes,
                duration_ms: None,
                overall_bitrate_bps: None,
                title: None,
                tracks: vec![track],
                chapters,
                attachments_count: 0,
                probe_warnings: Vec::new(),
                mediainfo_general_text: None,
            })
        }
        ContainerFormat::AttachmentFile => {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment.bin")
                .to_string();
            let ext_low = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            let mime_type = match ext_low.as_deref() {
                Some("jpg" | "jpeg") => Some("image/jpeg".to_string()),
                Some("png") => Some("image/png".to_string()),
                Some("webp") => Some("image/webp".to_string()),
                Some("bmp") => Some("image/bmp".to_string()),
                Some("gif") => Some("image/gif".to_string()),
                Some("ttf") => Some("application/x-truetype-font".to_string()),
                Some("otf") => Some("application/vnd.ms-opentype".to_string()),
                Some("woff") => Some("font/woff".to_string()),
                Some("woff2") => Some("font/woff2".to_string()),
                _ => None,
            };
            let is_cover_art = is_cover_art_attachment(Some(&file_name), mime_type.as_deref(), false);
            let codec_name = attachment_codec_label(&file_name, mime_type.as_deref(), None);
            let codec_id = mime_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".into());
            let track = Track {
                index: 0,
                container_track_id: None,
                ffprobe_stream_index: None,
                kind: TrackKind::Attachment,
                codec_id,
                codec_name,
                language: None,
                title: Some(file_name.clone()),
                is_default: false,
                is_forced: false,
                flags: TrackFlagsRfc9559::default(),
                delay_ms: 0,
                bitrate_bps: None,
                details: TrackDetails::Attachment(AttachmentTrackDetails {
                    file_name,
                    mime_type,
                    size_bytes: Some(file_size_bytes),
                    description: None,
                    is_cover_art,
                    width: None,
                    height: None,
                }),
                mediainfo_text: None,
            };
            Some(MediaGraph {
                path: path.to_path_buf(),
                container: ContainerFormat::AttachmentFile,
                file_size_bytes,
                duration_ms: None,
                overall_bitrate_bps: None,
                title: None,
                tracks: vec![track],
                chapters: Vec::new(),
                attachments_count: 1,
                probe_warnings: Vec::new(),
                mediainfo_general_text: None,
            })
        }
        ContainerFormat::Unknown => {
            // Detect standalone OGM text chapter files saved with `.txt`.
            let is_txt = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("txt"));
            if is_txt {
                if let Ok(raw) = tokio::fs::read_to_string(path).await {
                    if contains_ogm_chapters(&raw) {
                        let chapters = parse_ogm_chapters(&raw);
                        let track = Track {
                            index: 0,
                            container_track_id: None,
                            ffprobe_stream_index: None,
                            kind: TrackKind::Chapters,
                            codec_id: "C_OGM".to_string(),
                            codec_name: "OGM Text Chapters".to_string(),
                            language: chapters.first().and_then(|c| c.language.clone()),
                            title: None,
                            is_default: false,
                            is_forced: false,
                            flags: TrackFlagsRfc9559::default(),
                            delay_ms: 0,
                            bitrate_bps: None,
                            details: TrackDetails::Chapters(ChapterTrackDetails {
                                count: chapters.len() as u32,
                                format: "OGM Text".to_string(),
                            }),
                            mediainfo_text: None,
                        };
                        return Some(MediaGraph {
                            path: path.to_path_buf(),
                            container: ContainerFormat::ChaptersFile,
                            file_size_bytes,
                            duration_ms: None,
                            overall_bitrate_bps: None,
                            title: None,
                            tracks: vec![track],
                            chapters,
                            attachments_count: 0,
                            probe_warnings: Vec::new(),
                            mediainfo_general_text: None,
                        });
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn merge_probe_results(
    path: &Path,
    ext_guess: ContainerFormat,
    file_size_bytes: u64,
    ff: Option<&FfprobeOutput>,
    mi: Option<&MediaInfoOutput>,
    mi_text: Option<&MediaInfoTextSections>,
    mkv: Option<&MkvIdentifyOutput>,
    probe_warnings: Vec<String>,
) -> MediaGraph {
    let mi_tracks: &[MediaInfoTrack] = mi
        .and_then(|m| m.media.as_ref())
        .map(|m| m.track.as_slice())
        .unwrap_or(&[]);

    let mi_general = mi_tracks.iter().find(|t| t.track_type == "General");
    let mi_videos: Vec<&MediaInfoTrack> = mi_tracks.iter().filter(|t| t.track_type == "Video").collect();
    let mi_audios: Vec<&MediaInfoTrack> = mi_tracks.iter().filter(|t| t.track_type == "Audio").collect();
    let mi_texts: Vec<&MediaInfoTrack> = mi_tracks.iter().filter(|t| t.track_type == "Text").collect();

    let mkv_tracks: &[MkvTrack] = mkv.map(|m| m.tracks.as_slice()).unwrap_or(&[]);
    let mkv_videos: Vec<&MkvTrack> = mkv_tracks.iter().filter(|t| t.track_type == "video").collect();
    let mkv_audios: Vec<&MkvTrack> = mkv_tracks.iter().filter(|t| t.track_type == "audio").collect();
    let mkv_subs: Vec<&MkvTrack> = mkv_tracks.iter().filter(|t| t.track_type == "subtitles").collect();

    let container = resolve_container(ext_guess, ff, mi_general, mkv);

    let duration_ms = mi_general
        .and_then(|g| g.get_f64("Duration").map(|s| (s * 1000.0).round() as u64))
        .or_else(|| {
            ff.and_then(|f| f.format.as_ref())
                .and_then(|fmt| fmt.duration.as_deref())
                .and_then(|s| s.parse::<f64>().ok())
                .map(|s| (s * 1000.0).round() as u64)
        })
        .or_else(|| {
            mkv.and_then(|m| m.container.as_ref())
                .and_then(|c| c.properties.duration)
                .map(|ns| ns / 1_000_000)
        });

    let overall_bitrate_bps = mi_general
        .and_then(|g| g.get_u64("OverallBitRate"))
        .or_else(|| {
            ff.and_then(|f| f.format.as_ref())
                .and_then(|fmt| fmt.bit_rate.as_deref())
                .and_then(|s| s.parse::<u64>().ok())
        });

    let title = mkv
        .and_then(|m| m.container.as_ref())
        .and_then(|c| c.properties.title.clone())
        .or_else(|| mi_general.and_then(|g| g.get_str("Title")))
        .or_else(|| {
            ff.and_then(|f| f.format.as_ref())
                .and_then(|fmt| fmt.tag_ci("title").map(ToString::to_string))
        });

    let attachments_count = mkv
        .map(|m| m.attachments.len() as u32)
        .unwrap_or_else(|| {
            ff.map(|f| {
                f.streams
                    .iter()
                    .filter(|s| {
                        s.codec_type.as_deref() == Some("attachment")
                            || s.disposition.attached_pic == 1
                    })
                    .count() as u32
            })
            .unwrap_or(0)
        });

    let mut chapters = extract_chapters(ff);
    if chapters.is_empty() {
        if let Some(menu_block) = mi_text.and_then(|t| t.menus.first()) {
            chapters = parse_mediainfo_menu_chapters(menu_block);
        }
    }
    let mut tracks = build_tracks(
        ff,
        &mi_videos,
        &mi_audios,
        &mi_texts,
        mi_text,
        &mkv_videos,
        &mkv_audios,
        &mkv_subs,
        mkv.is_some(),
    );
    if !chapters.is_empty() {
        let index = tracks.len() as u32;
        tracks.push(build_chapters_track(
            index,
            container,
            &chapters,
            mi_text.and_then(|t| t.menus.first().cloned()),
        ));
    }

    let attachment_tracks = build_attachment_tracks(tracks.len() as u32, mkv, ff);
    let attachments_count = if !attachment_tracks.is_empty() {
        attachment_tracks.len() as u32
    } else {
        attachments_count
    };
    tracks.extend(attachment_tracks);

    MediaGraph {
        path: path.to_path_buf(),
        container,
        file_size_bytes,
        duration_ms,
        overall_bitrate_bps,
        title,
        tracks,
        chapters,
        attachments_count,
        probe_warnings,
        mediainfo_general_text: mi_text.and_then(|t| t.general.clone()),
    }
}

fn resolve_container(
    ext_guess: ContainerFormat,
    ff: Option<&FfprobeOutput>,
    mi_general: Option<&MediaInfoTrack>,
    mkv: Option<&MkvIdentifyOutput>,
) -> ContainerFormat {
    if ext_guess != ContainerFormat::Unknown {
        return ext_guess;
    }
    if let Some(m) = mkv {
        if let Some(t) = m.container.as_ref().and_then(|c| c.container_type.as_deref()) {
            let low = t.to_ascii_lowercase();
            if low.contains("webm") {
                return ContainerFormat::WebM;
            }
            if low.contains("matroska") {
                return ContainerFormat::Matroska;
            }
        }
    }
    if let Some(fmt) = mi_general.and_then(|g| g.get_str("Format")) {
        let low = fmt.to_ascii_lowercase();
        if low.contains("matroska") {
            return ContainerFormat::Matroska;
        }
        if low.contains("webm") {
            return ContainerFormat::WebM;
        }
        if low.contains("mpeg-4") {
            return ContainerFormat::Mp4;
        }
        if low.contains("quicktime") {
            return ContainerFormat::Mov;
        }
        if low.contains("bdav") {
            return ContainerFormat::M2ts;
        }
        if low.contains("mpeg-ts") {
            return ContainerFormat::MpegTs;
        }
        if low.contains("hevc") {
            return ContainerFormat::RawHevc;
        }
        if low.contains("avc") {
            return ContainerFormat::RawAvc;
        }
    }
    if let Some(name) = ff.and_then(|f| f.format.as_ref()).and_then(|f| f.format_name.as_deref()) {
        if name.contains("matroska") {
            return ContainerFormat::Matroska;
        }
        if name.contains("mp4") {
            return ContainerFormat::Mp4;
        }
        if name.contains("mpegts") {
            return ContainerFormat::MpegTs;
        }
        if name.contains("hevc") {
            return ContainerFormat::RawHevc;
        }
    }
    ContainerFormat::Unknown
}

fn extract_chapters(ff: Option<&FfprobeOutput>) -> Vec<Chapter> {
    let Some(ff) = ff else {
        return Vec::new();
    };
    ff.chapters
        .iter()
        .enumerate()
        .map(|(idx, ch)| {
            let start_ms = ch
                .start_time
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .map(|s| (s * 1000.0).round() as u64)
                .unwrap_or(0);
            let end_ms = ch
                .end_time
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .map(|s| (s * 1000.0).round() as u64);
            let title = ch
                .tags
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("title"))
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| format!("Chapter {:02}", idx + 1));

            Chapter {
                start_ms,
                end_ms,
                title,
                language: None,
            }
        })
        .collect()
}

fn match_mediainfo_track<'a>(
    candidates: &[&'a MediaInfoTrack],
    used: &mut HashSet<usize>,
    ff_stream_index: u32,
    ff_native_id: Option<u64>,
    ordinal: usize,
) -> Option<(usize, &'a MediaInfoTrack)> {
    // 1. Exact native container ID match (e.g. MP4 tkhd ID, Matroska TrackNumber, TS PID).
    if let Some(nid) = ff_native_id {
        if let Some((idx, &track)) = candidates
            .iter()
            .enumerate()
            .find(|(idx, t)| !used.contains(idx) && t.get_u64("ID") == Some(nid))
        {
            used.insert(idx);
            return Some((idx, track));
        }
    }

    // 2. StreamOrder match (provided both IDs do not exist and conflict).
    if let Some((idx, &track)) = candidates.iter().enumerate().find(|(idx, t)| {
        if used.contains(idx) || t.get_u32("StreamOrder") != Some(ff_stream_index) {
            return false;
        }
        match (ff_native_id, t.get_u64("ID")) {
            (Some(fid), Some(mid)) => fid == mid,
            _ => true,
        }
    }) {
        used.insert(idx);
        return Some((idx, track));
    }

    // 3. Ordinal fallback if unused and its ID does not conflict with ffprobe's native ID.
    if let Some(&track) = candidates.get(ordinal) {
        if !used.contains(&ordinal) {
            let conflicts = matches!(
                (ff_native_id, track.get_u64("ID")),
                (Some(fid), Some(mid)) if fid != mid
            );
            if !conflicts {
                used.insert(ordinal);
                return Some((ordinal, track));
            }
        }
    }

    None
}

fn match_mkv_track<'a>(
    candidates: &[&'a MkvTrack],
    used_ids: &mut HashSet<u64>,
    native_id: Option<u64>,
    ordinal: usize,
) -> Option<&'a MkvTrack> {
    if let Some(nid) = native_id {
        // 1. Exact container track number match (MP4 tkhd ID, Matroska TrackNumber, TS PID).
        if let Some(&m) = candidates
            .iter()
            .find(|m| !used_ids.contains(&m.id) && m.properties.number == Some(nid))
        {
            used_ids.insert(m.id);
            return Some(m);
        }

        // 2. Ordinal fallback only when the candidate does not expose `properties.number`.
        if let Some(&m) = candidates.get(ordinal) {
            if !used_ids.contains(&m.id) && m.properties.number.is_none() {
                used_ids.insert(m.id);
                return Some(m);
            }
        }
        return None;
    }

    if let Some(&m) = candidates.get(ordinal) {
        if !used_ids.contains(&m.id) {
            used_ids.insert(m.id);
            return Some(m);
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
fn build_tracks(
    ff: Option<&FfprobeOutput>,
    mi_videos: &[&MediaInfoTrack],
    mi_audios: &[&MediaInfoTrack],
    mi_texts: &[&MediaInfoTrack],
    mi_text: Option<&MediaInfoTextSections>,
    mkv_videos: &[&MkvTrack],
    mkv_audios: &[&MkvTrack],
    mkv_subs: &[&MkvTrack],
    mkv_identified: bool,
) -> Vec<Track> {
    let mut tracks = Vec::new();
    let mut used_mi_videos = HashSet::new();
    let mut used_mi_audios = HashSet::new();
    let mut used_mi_texts = HashSet::new();
    let mut used_mkv_ids = HashSet::new();

    if let Some(ff) = ff {
        let mut vid_ord = 0usize;
        let mut aud_ord = 0usize;
        let mut sub_ord = 0usize;

        for stream in &ff.streams {
            if stream.disposition.attached_pic == 1 {
                continue;
            }
            let kind = match stream.codec_type.as_deref() {
                Some("video") => TrackKind::Video,
                Some("audio") => TrackKind::Audio,
                Some("subtitle") => TrackKind::Subtitle,
                _ => continue,
            };

            let ff_native_id = stream.id.as_deref().and_then(parse_hex_or_dec_u64);

            let (mi_t, mi_txt, mkv_t) = match kind {
                TrackKind::Video => {
                    let mi_match = match_mediainfo_track(
                        mi_videos,
                        &mut used_mi_videos,
                        stream.index,
                        ff_native_id,
                        vid_ord,
                    );
                    let mi_t = mi_match.map(|(_, t)| t);
                    let mi_txt = mi_match
                        .and_then(|(idx, _)| mi_text.and_then(|t| t.videos.get(idx).cloned()));
                    let native_id = ff_native_id.or_else(|| mi_t.and_then(|t| t.get_u64("ID")));
                    let mkv_t =
                        match_mkv_track(mkv_videos, &mut used_mkv_ids, native_id, vid_ord);
                    vid_ord += 1;
                    (mi_t, mi_txt, mkv_t)
                }
                TrackKind::Audio => {
                    let mi_match = match_mediainfo_track(
                        mi_audios,
                        &mut used_mi_audios,
                        stream.index,
                        ff_native_id,
                        aud_ord,
                    );
                    let mi_t = mi_match.map(|(_, t)| t);
                    let mi_txt = mi_match
                        .and_then(|(idx, _)| mi_text.and_then(|t| t.audios.get(idx).cloned()));
                    let native_id = ff_native_id.or_else(|| mi_t.and_then(|t| t.get_u64("ID")));
                    let mkv_t =
                        match_mkv_track(mkv_audios, &mut used_mkv_ids, native_id, aud_ord);
                    aud_ord += 1;
                    (mi_t, mi_txt, mkv_t)
                }
                TrackKind::Subtitle => {
                    let mi_match = match_mediainfo_track(
                        mi_texts,
                        &mut used_mi_texts,
                        stream.index,
                        ff_native_id,
                        sub_ord,
                    );
                    let mi_t = mi_match.map(|(_, t)| t);
                    let mi_txt = mi_match
                        .and_then(|(idx, _)| mi_text.and_then(|t| t.texts.get(idx).cloned()));
                    let native_id = ff_native_id.or_else(|| mi_t.and_then(|t| t.get_u64("ID")));
                    let mkv_t = match_mkv_track(mkv_subs, &mut used_mkv_ids, native_id, sub_ord);
                    sub_ord += 1;
                    (mi_t, mi_txt, mkv_t)
                }
                TrackKind::Chapters | TrackKind::Attachment => continue,
            };

            let index = tracks.len() as u32;
            tracks.push(build_single_track(
                index,
                kind,
                Some(stream),
                mi_t,
                mi_txt,
                mkv_t,
                mkv_identified,
            ));
        }
    } else {
        // Pure MediaInfo fallback when ffprobe is unavailable or fails
        for (i, &mi_t) in mi_videos.iter().enumerate() {
            let idx = tracks.len() as u32;
            let native_id = mi_t.get_u64("ID");
            let mkv_t = match_mkv_track(mkv_videos, &mut used_mkv_ids, native_id, i);
            tracks.push(build_single_track(
                idx,
                TrackKind::Video,
                None,
                Some(mi_t),
                mi_text.and_then(|t| t.videos.get(i).cloned()),
                mkv_t,
                mkv_identified,
            ));
        }
        for (i, &mi_t) in mi_audios.iter().enumerate() {
            let idx = tracks.len() as u32;
            let native_id = mi_t.get_u64("ID");
            let mkv_t = match_mkv_track(mkv_audios, &mut used_mkv_ids, native_id, i);
            tracks.push(build_single_track(
                idx,
                TrackKind::Audio,
                None,
                Some(mi_t),
                mi_text.and_then(|t| t.audios.get(i).cloned()),
                mkv_t,
                mkv_identified,
            ));
        }
        for (i, &mi_t) in mi_texts.iter().enumerate() {
            let idx = tracks.len() as u32;
            let native_id = mi_t.get_u64("ID");
            let mkv_t = match_mkv_track(mkv_subs, &mut used_mkv_ids, native_id, i);
            tracks.push(build_single_track(
                idx,
                TrackKind::Subtitle,
                None,
                Some(mi_t),
                mi_text.and_then(|t| t.texts.get(i).cloned()),
                mkv_t,
                mkv_identified,
            ));
        }
    }

    tracks
}

fn build_single_track(
    index: u32,
    kind: TrackKind,
    ff: Option<&FfprobeStream>,
    mi: Option<&MediaInfoTrack>,
    mediainfo_text: Option<String>,
    mkv: Option<&MkvTrack>,
    mkv_identified: bool,
) -> Track {
    let container_track_id = if mkv_identified {
        mkv.map(|m| m.id)
    } else {
        mi.and_then(|t| t.get_u64("ID"))
            .or_else(|| ff.and_then(|s| parse_hex_or_dec_u64(s.id.as_deref()?)))
    };

    let ffprobe_stream_index = ff.map(|s| s.index);

    let codec_id = mkv
        .and_then(|m| m.properties.codec_id.clone())
        .or_else(|| mi.and_then(|t| t.get_str("CodecID")))
        .or_else(|| ff.and_then(|s| s.codec_tag_string.clone()))
        .or_else(|| ff.and_then(|s| s.codec_name.clone()))
        .unwrap_or_else(|| "unknown".into());

    let codec_name = mi
        .and_then(|t| t.get_str("Format_Commercial_IfAny").or_else(|| t.get_str("Format")))
        .or_else(|| mkv.and_then(|m| m.codec.clone()))
        .or_else(|| ff.and_then(|s| s.codec_name.clone()))
        .unwrap_or_else(|| "unknown".into());

    let mkv_lang = mkv.and_then(|m| {
        m.properties
            .language_ietf
            .clone()
            .or_else(|| m.properties.language.clone())
    });
    let mi_lang = mi.and_then(|t| t.get_str("Language"));
    let ff_lang = ff.and_then(|s| s.tag_ci("language").map(ToString::to_string));
    let is_defined_lang = |l: &String| {
        let trimmed = l.trim();
        !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("und")
    };
    let language = mkv_lang
        .as_ref()
        .filter(|l| is_defined_lang(l))
        .or_else(|| mi_lang.as_ref().filter(|l| is_defined_lang(l)))
        .or_else(|| ff_lang.as_ref().filter(|l| is_defined_lang(l)))
        .cloned()
        .or(mkv_lang)
        .or(mi_lang)
        .or(ff_lang);

    let title = mkv
        .and_then(|m| m.properties.track_name.clone())
        .or_else(|| mi.and_then(|t| t.get_str("Title")))
        .or_else(|| ff.and_then(|s| s.tag_ci("title").map(ToString::to_string)));

    let is_default = mkv
        .and_then(|m| m.properties.default_track)
        .or_else(|| mi.and_then(|t| t.get_bool_yes("Default")))
        .unwrap_or_else(|| ff.map(|s| s.disposition.default == 1).unwrap_or(false));

    let is_forced = mkv
        .and_then(|m| m.properties.forced_track)
        .or_else(|| mi.and_then(|t| t.get_bool_yes("Forced")))
        .unwrap_or_else(|| ff.map(|s| s.disposition.forced == 1).unwrap_or(false));

    let flags = TrackFlagsRfc9559 {
        commentary: mkv
            .and_then(|m| m.properties.flag_commentary)
            .unwrap_or_else(|| ff.is_some_and(|s| s.disposition.comment == 1)),
        hearing_impaired: mkv
            .and_then(|m| m.properties.flag_hearing_impaired)
            .unwrap_or_else(|| ff.is_some_and(|s| s.disposition.hearing_impaired == 1)),
        visual_impaired: mkv
            .and_then(|m| m.properties.flag_visual_impaired)
            .unwrap_or_else(|| ff.is_some_and(|s| s.disposition.visual_impaired == 1)),
        text_descriptions: mkv
            .and_then(|m| m.properties.flag_text_descriptions)
            .unwrap_or_else(|| ff.is_some_and(|s| s.disposition.descriptions == 1)),
        original: mkv
            .and_then(|m| m.properties.flag_original)
            .unwrap_or_else(|| ff.is_some_and(|s| s.disposition.original == 1)),
        enabled: mkv
            .and_then(|m| m.properties.enabled_track)
            .unwrap_or(true),
    };

    let delay_ms = mi
        .and_then(|t| {
            t.get_f64("Delay")
                .or_else(|| t.get_f64("Video_Delay"))
                .map(|s| (s * 1000.0).round() as i64)
        })
        .or_else(|| mkv.and_then(|m| m.properties.minimum_timestamp.map(|ns| ns / 1_000_000)))
        .unwrap_or(0);

    let bitrate_bps = mi
        .and_then(|t| t.get_u64("BitRate"))
        .or_else(|| ff.and_then(|s| s.bit_rate.as_deref()?.parse::<u64>().ok()));

    let details = match kind {
        TrackKind::Video => TrackDetails::Video(build_video_details(ff, mi)),
        TrackKind::Audio => TrackDetails::Audio(build_audio_details(ff, mi, &codec_id, &codec_name)),
        TrackKind::Subtitle => {
            TrackDetails::Subtitle(build_subtitle_details(ff, mi, &codec_id, &codec_name))
        }
        TrackKind::Chapters => TrackDetails::Chapters(ChapterTrackDetails {
            count: 0,
            format: "Chapters".into(),
        }),
        TrackKind::Attachment => TrackDetails::Attachment(AttachmentTrackDetails {
            file_name: title.clone().unwrap_or_else(|| "attachment.bin".into()),
            mime_type: None,
            size_bytes: None,
            description: None,
            is_cover_art: false,
            width: None,
            height: None,
        }),
    };

    Track {
        index,
        container_track_id,
        ffprobe_stream_index,
        kind,
        codec_id,
        codec_name,
        language,
        title,
        is_default,
        is_forced,
        flags,
        delay_ms,
        bitrate_bps,
        details,
        mediainfo_text,
    }
}

fn build_video_details(
    ff: Option<&FfprobeStream>,
    mi: Option<&MediaInfoTrack>,
) -> VideoTrackDetails {
    let width = mi
        .and_then(|t| t.get_u32("Width"))
        .or_else(|| ff.and_then(|s| s.width))
        .unwrap_or(0);
    let height = mi
        .and_then(|t| t.get_u32("Height"))
        .or_else(|| ff.and_then(|s| s.height))
        .unwrap_or(0);

    let frame_rate = mi
        .and_then(|t| {
            let num = t.get_u32("FrameRate_Num")?;
            let den = t.get_u32("FrameRate_Den")?;
            let r = Rational { num, den };
            is_sane_video_fps(r).then_some(r)
        })
        .or_else(|| {
            ff.and_then(|s| parse_rational(s.avg_frame_rate.as_deref()?))
                .filter(|&r| is_sane_video_fps(r))
        })
        .or_else(|| {
            mi.and_then(|t| fps_float_to_rational(t.get_f64("FrameRate")?))
                .filter(|&r| is_sane_video_fps(r))
        })
        .or_else(|| {
            ff.and_then(|s| parse_rational(s.r_frame_rate.as_deref()?))
                .filter(|&r| is_sane_video_fps(r))
        });

    let bit_depth = mi
        .and_then(|t| t.get_u32("BitDepth").map(|v| v as u8))
        .or_else(|| {
            ff.and_then(|s| {
                s.bits_per_raw_sample
                    .as_deref()
                    .and_then(|b| b.parse::<u8>().ok())
                    .or_else(|| infer_bit_depth_from_pix_fmt(s.pix_fmt.as_deref()?))
            })
        });

    let color_primaries = mi
        .and_then(|t| t.get_str("colour_primaries"))
        .or_else(|| ff.and_then(|s| s.color_primaries.clone()));
    let transfer_characteristics = mi
        .and_then(|t| t.get_str("transfer_characteristics"))
        .or_else(|| ff.and_then(|s| s.color_transfer.clone()));
    let matrix_coefficients = mi
        .and_then(|t| t.get_str("matrix_coefficients"))
        .or_else(|| ff.and_then(|s| s.color_space.clone()));

    let hdr = parse_hdr_info(ff, mi, transfer_characteristics.as_deref());

    VideoTrackDetails {
        width,
        height,
        frame_rate,
        bit_depth,
        color_primaries,
        transfer_characteristics,
        matrix_coefficients,
        hdr,
    }
}

fn parse_hdr_info(
    ff: Option<&FfprobeStream>,
    mi: Option<&MediaInfoTrack>,
    transfer: Option<&str>,
) -> HdrInfo {
    let mut hdr = HdrInfo::default();

    if let Some(t) = mi {
        let hdr_fmt = t.get_str("HDR_Format").unwrap_or_default();
        let hdr_profile = t.get_str("HDR_Format_Profile").unwrap_or_default();
        let hdr_level = t.get_str("HDR_Format_Level").unwrap_or_default();
        let hdr_settings = t.get_str("HDR_Format_Settings").unwrap_or_default();
        let hdr_compat = t.get_str("HDR_Format_Compatibility").unwrap_or_default();
        let hdr_string = t.get_str("HDR_Format_String").unwrap_or_default();
        let combined = format!(
            "{hdr_fmt} {hdr_profile} {hdr_level} {hdr_settings} {hdr_compat} {hdr_string}"
        );
        let low = combined.to_ascii_lowercase();
        let extra_dv_profile = extract_mediainfo_extra_dv_profile(t);

        if low.contains("hdr10+") || low.contains("smpte st 2094 app 4") {
            hdr.has_hdr10_plus = true;
            hdr.is_hdr10 = true;
        }
        if low.contains("hdr10") || low.contains("smpte st 2086") {
            hdr.is_hdr10 = true;
        }
        if low.contains("dolby vision")
            || low.contains("dvhe.")
            || low.contains("dvh1.")
            || low.contains("dav1.")
            || extra_dv_profile.is_some()
        {
            hdr.dolby_vision = Some(parse_dv_from_mediainfo(
                &hdr_profile,
                &hdr_level,
                &hdr_settings,
                &hdr_compat,
                &combined,
                extra_dv_profile.as_deref(),
            ));
        }

        hdr.max_cll = t.get_str("MaxCLL").and_then(|s| parse_first_u32(&s));
        hdr.max_fall = t.get_str("MaxFALL").and_then(|s| parse_first_u32(&s));

        let md_prim = t.get_str("MasteringDisplay_ColorPrimaries");
        let md_lum = t.get_str("MasteringDisplay_Luminance");
        hdr.mastering_display = match (md_prim, md_lum) {
            (Some(p), Some(l)) => Some(format!("{p}, {l}")),
            (Some(p), None) => Some(p),
            (None, Some(l)) => Some(l),
            (None, None) => None,
        };
    }

    if let Some(tr) = transfer {
        let low = tr.to_ascii_lowercase();
        if low.contains("hlg") || low.contains("arib-std-b67") {
            hdr.is_hlg = true;
        } else if (low.contains("pq") || low.contains("smpte2084")) && hdr.dolby_vision.is_none() {
            hdr.is_hdr10 = true;
        }
    }

    // Supplement / fallback from ffprobe side_data
    if let Some(stream) = ff {
        for sd in &stream.side_data_list {
            let sd_type = sd
                .get("side_data_type")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_ascii_lowercase();

            if sd_type.contains("dovi") && hdr.dolby_vision.is_none() {
                let profile_num = sd.get("dv_profile").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
                let compat_id = sd
                    .get("dv_bl_signal_compatibility_id")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u8);
                let has_rpu = sd
                    .get("rpu_present_flag")
                    .and_then(|v| v.as_u64())
                    .map(|v| v == 1)
                    .unwrap_or(true);
                let has_el = sd
                    .get("el_present_flag")
                    .and_then(|v| v.as_u64())
                    .map(|v| v == 1)
                    .unwrap_or(false);

                let profile = map_dv_profile(profile_num, compat_id);
                if compat_id == Some(1) {
                    hdr.is_hdr10 = true;
                }
                hdr.dolby_vision = Some(DolbyVisionInfo {
                    profile,
                    codec_string: None,
                    enhancement_layer: if has_el || profile == DolbyVisionProfile::Profile7 {
                        Some(EnhancementLayerType::Unknown)
                    } else {
                        None
                    },
                    has_rpu,
                    bl_signal_compatibility_id: compat_id,
                });
            } else if sd_type.contains("content light level") {
                if hdr.max_cll.is_none() {
                    hdr.max_cll = sd.get("max_content").and_then(|v| v.as_u64()).map(|v| v as u32);
                }
                if hdr.max_fall.is_none() {
                    hdr.max_fall = sd.get("max_average").and_then(|v| v.as_u64()).map(|v| v as u32);
                }
            } else if sd_type.contains("mastering display") {
                hdr.is_hdr10 = true;
            }
        }
    }

    hdr
}

fn extract_mediainfo_extra_dv_profile(t: &MediaInfoTrack) -> Option<String> {
    let extra = t.fields.get("extra")?.as_object()?;
    let dv = extra.get("DolbyVision")?;
    let obj = dv.as_array().and_then(|a| a.first()).or(Some(dv))?.as_object()?;
    let prof = obj.get("Profile")?;
    match prof {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_dv_from_mediainfo(
    hdr_profile: &str,
    hdr_level: &str,
    hdr_settings: &str,
    hdr_compat: &str,
    combined: &str,
    extra_profile: Option<&str>,
) -> DolbyVisionInfo {
    let low = combined.to_ascii_lowercase();
    let prof_low = hdr_profile.to_ascii_lowercase();
    let extra_low = extra_profile.map(|s| s.trim().to_ascii_lowercase());

    let mut codec_string = combined
        .split(|c: char| c.is_whitespace() || c == ',' || c == '/')
        .find(|tok| {
            let t = tok.to_ascii_lowercase();
            t.starts_with("dvhe.")
                || t.starts_with("dvh1.")
                || t.starts_with("dav1.")
                || t.starts_with("dvav.")
        })
        .map(ToString::to_string);

    // MediaInfo v25+ splits `HDR_Format_Profile` ("dvhe.08 / ") and `HDR_Format_Level` ("06 / ")
    if let Some(cs) = codec_string.as_mut() {
        if cs.matches('.').count() == 1 {
            if let Some(level_tok) = hdr_level
                .split(|c: char| c.is_whitespace() || c == ',' || c == '/')
                .map(str::trim)
                .find(|s| s.len() == 2 && s.chars().all(|c| c.is_ascii_digit()))
            {
                cs.push('.');
                cs.push_str(level_tok);
            }
        }
    }

    let cs_low = codec_string.as_deref().unwrap_or_default().to_ascii_lowercase();
    let has_codec_prefix = |code: &str| {
        let p_he = format!("dvhe.{code}");
        let p_h1 = format!("dvh1.{code}");
        let p_av = format!("dvav.{code}");
        let p_a1 = format!("dav1.{code}");
        cs_low.starts_with(&p_he)
            || cs_low.starts_with(&p_h1)
            || cs_low.starts_with(&p_av)
            || cs_low.starts_with(&p_a1)
            || prof_low.contains(&p_he)
            || prof_low.contains(&p_h1)
            || prof_low.contains(&p_av)
            || prof_low.contains(&p_a1)
    };
    let is_extra = |expected: &str| {
        extra_low
            .as_deref()
            .is_some_and(|p| p == expected || p.starts_with(&format!("{expected}.")))
    };

    let profile = if has_codec_prefix("07")
        || low.contains("07.")
        || low.contains("profile 7")
        || is_extra("7")
    {
        DolbyVisionProfile::Profile7
    } else if has_codec_prefix("08")
        || low.contains("08.")
        || low.contains("profile 8")
        || is_extra("8")
    {
        if cs_low.starts_with("dvhe.08.06")
            || cs_low.starts_with("dvh1.08.06")
            || low.contains("08.06")
            || low.contains("profile 8.1")
            || extra_low.as_deref() == Some("8.1")
            || hdr_compat.to_ascii_lowercase().contains("hdr10")
        {
            DolbyVisionProfile::Profile8_1
        } else if low.contains("profile 8.2") || extra_low.as_deref() == Some("8.2") {
            DolbyVisionProfile::Profile8_2
        } else if low.contains("profile 8.4")
            || extra_low.as_deref() == Some("8.4")
            || hdr_compat.to_ascii_lowercase().contains("hlg")
        {
            DolbyVisionProfile::Profile8_4
        } else {
            DolbyVisionProfile::Profile8_1
        }
    } else if has_codec_prefix("05")
        || low.contains("05.")
        || low.contains("profile 5")
        || is_extra("5")
    {
        DolbyVisionProfile::Profile5
    } else if has_codec_prefix("04")
        || low.contains("04.")
        || low.contains("profile 4")
        || is_extra("4")
    {
        DolbyVisionProfile::Profile4
    } else if has_codec_prefix("09") || low.contains("profile 9") || is_extra("9") {
        DolbyVisionProfile::Other(9)
    } else if has_codec_prefix("10") || low.contains("profile 10") || is_extra("10") {
        DolbyVisionProfile::Other(10)
    } else {
        DolbyVisionProfile::Other(0)
    };

    let has_el = hdr_settings.to_ascii_uppercase().contains("EL")
        || profile == DolbyVisionProfile::Profile7;

    let enhancement_layer = if has_el {
        if low.contains("fel") {
            Some(EnhancementLayerType::Fel)
        } else if low.contains("mel") {
            Some(EnhancementLayerType::Mel)
        } else {
            Some(EnhancementLayerType::Unknown)
        }
    } else {
        None
    };

    let bl_signal_compatibility_id = if hdr_compat.to_ascii_lowercase().contains("hdr10")
        || hdr_compat.to_ascii_lowercase().contains("blu-ray")
        || matches!(
            profile,
            DolbyVisionProfile::Profile7 | DolbyVisionProfile::Profile8_1
        )
    {
        Some(1)
    } else if profile == DolbyVisionProfile::Profile8_4 {
        Some(4)
    } else if profile == DolbyVisionProfile::Profile5 {
        Some(0)
    } else {
        None
    };

    let has_rpu = !hdr_profile.is_empty() || low.contains("rpu") || codec_string.is_some();

    DolbyVisionInfo {
        profile,
        codec_string,
        enhancement_layer,
        has_rpu,
        bl_signal_compatibility_id,
    }
}

fn map_dv_profile(profile_num: u8, compat_id: Option<u8>) -> DolbyVisionProfile {
    match (profile_num, compat_id) {
        (4, _) => DolbyVisionProfile::Profile4,
        (5, _) => DolbyVisionProfile::Profile5,
        (7, _) => DolbyVisionProfile::Profile7,
        (8, Some(1)) => DolbyVisionProfile::Profile8_1,
        (8, Some(2)) => DolbyVisionProfile::Profile8_2,
        (8, Some(4)) => DolbyVisionProfile::Profile8_4,
        (8, _) => DolbyVisionProfile::Profile8_1,
        (n, _) => DolbyVisionProfile::Other(n),
    }
}

fn build_audio_details(
    ff: Option<&FfprobeStream>,
    mi: Option<&MediaInfoTrack>,
    codec_id: &str,
    codec_name: &str,
) -> AudioTrackDetails {
    let channels = mi
        .and_then(|t| t.get_u32("Channels").map(|c| c as u8))
        .or_else(|| ff.and_then(|s| s.channels.map(|c| c as u8)))
        .unwrap_or(2);

    let channel_layout = mi
        .and_then(|t| t.get_str("ChannelLayout"))
        .or_else(|| ff.and_then(|s| s.channel_layout.clone()));

    let sample_rate_hz = mi
        .and_then(|t| t.get_u32("SamplingRate"))
        .or_else(|| ff.and_then(|s| s.sample_rate.as_deref()?.parse::<u32>().ok()));

    let combined = format!(
        "{codec_id} {codec_name} {} {} {}",
        mi.and_then(|t| t.get_str("Format_AdditionalFeatures")).unwrap_or_default(),
        mi.and_then(|t| t.get_str("Compression_Mode")).unwrap_or_default(),
        ff.and_then(|s| s.profile.clone()).unwrap_or_default()
    )
    .to_ascii_lowercase();

    let has_atmos = combined.contains("atmos") || combined.contains("joc");
    let has_dts_x = combined.contains("dts:x") || combined.contains("xll x");
    let is_lossless = combined.contains("lossless")
        || combined.contains("truehd")
        || combined.contains("mlp")
        || combined.contains("dts-hd ma")
        || combined.contains("xll")
        || combined.contains("flac")
        || combined.contains("alac")
        || combined.contains("pcm");

    let dialnorm_db = mi
        .and_then(|t| t.get_str("dialnorm"))
        .and_then(|s| s.trim().parse::<i8>().ok());

    AudioTrackDetails {
        channels,
        channel_layout,
        sample_rate_hz,
        is_lossless,
        has_atmos,
        has_dts_x,
        dialnorm_db,
    }
}

fn build_subtitle_details(
    ff: Option<&FfprobeStream>,
    mi: Option<&MediaInfoTrack>,
    codec_id: &str,
    codec_name: &str,
) -> SubtitleTrackDetails {
    let combined = format!(
        "{codec_id} {codec_name} {}",
        ff.and_then(|s| s.codec_name.clone()).unwrap_or_default()
    )
    .to_ascii_lowercase();

    let mi_fmt = mi
        .and_then(|t| t.get_str("Format"))
        .unwrap_or_default()
        .to_ascii_lowercase();

    let all = format!("{combined} {mi_fmt}");

    let format = if all.contains("pgs") || all.contains("hdmv_pgs") {
        SubtitleFormat::Pgs
    } else if all.contains("vobsub") || all.contains("dvd_subtitle") {
        SubtitleFormat::VobSub
    } else if all.contains("ass") || all.contains("ssa") {
        SubtitleFormat::Ass
    } else if all.contains("subrip") || all.contains("srt") || all.contains("s_text/utf8") {
        SubtitleFormat::Srt
    } else if all.contains("webvtt") || all.contains("vtt") {
        SubtitleFormat::WebVtt
    } else if all.contains("tx3g") || all.contains("timed text") || all.contains("mov_text") {
        SubtitleFormat::Ttxt
    } else {
        SubtitleFormat::Unknown
    };

    let is_graphical = matches!(format, SubtitleFormat::Pgs | SubtitleFormat::VobSub);

    SubtitleTrackDetails {
        is_graphical,
        format,
    }
}

/// Rejects bogus MPEG-TS timebase values reported as `r_frame_rate` (such as `90000/1`).
pub(crate) fn is_sane_video_fps(r: Rational) -> bool {
    if r.num == 0 || r.den == 0 {
        return false;
    }
    let fps = r.num as f64 / r.den as f64;
    fps.is_finite() && (0.5..=240.0).contains(&fps)
}

fn chapter_format_label(container: ContainerFormat) -> String {
    match container {
        ContainerFormat::Matroska | ContainerFormat::WebM => "Matroska XML".into(),
        ContainerFormat::Mp4 | ContainerFormat::Mov => "MP4 / QuickTime".into(),
        ContainerFormat::MpegTs | ContainerFormat::M2ts => "MPEG-TS".into(),
        ContainerFormat::ChaptersFile => "Chapters File".into(),
        _ => "Container Chapters".into(),
    }
}

fn is_cover_art_attachment(
    file_name: Option<&str>,
    mime_type: Option<&str>,
    attached_pic: bool,
) -> bool {
    if attached_pic {
        return true;
    }
    if let Some(mime) = mime_type {
        if mime.trim().to_ascii_lowercase().starts_with("image/") {
            return true;
        }
    }
    if let Some(name) = file_name {
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if matches!(
            ext.as_deref(),
            Some("jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif")
        ) {
            return true;
        }
    }
    false
}

fn attachment_codec_label(
    file_name: &str,
    mime_type: Option<&str>,
    ff_codec: Option<&str>,
) -> String {
    let mime_low = mime_type.map(|m| m.trim().to_ascii_lowercase());
    let codec_low = ff_codec.map(|c| c.trim().to_ascii_lowercase());
    let ext_low = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    if matches!(mime_low.as_deref(), Some("image/jpeg" | "image/jpg"))
        || matches!(codec_low.as_deref(), Some("mjpeg" | "jpeg"))
        || matches!(ext_low.as_deref(), Some("jpg" | "jpeg"))
    {
        return "JPEG".into();
    }
    if matches!(mime_low.as_deref(), Some("image/png"))
        || matches!(codec_low.as_deref(), Some("png"))
        || matches!(ext_low.as_deref(), Some("png"))
    {
        return "PNG".into();
    }
    if matches!(mime_low.as_deref(), Some("image/webp"))
        || matches!(codec_low.as_deref(), Some("webp"))
        || matches!(ext_low.as_deref(), Some("webp"))
    {
        return "WebP".into();
    }
    if matches!(mime_low.as_deref(), Some("image/bmp"))
        || matches!(codec_low.as_deref(), Some("bmp"))
        || matches!(ext_low.as_deref(), Some("bmp"))
    {
        return "BMP".into();
    }
    if matches!(mime_low.as_deref(), Some("image/gif"))
        || matches!(codec_low.as_deref(), Some("gif"))
        || matches!(ext_low.as_deref(), Some("gif"))
    {
        return "GIF".into();
    }
    if matches!(
        mime_low.as_deref(),
        Some("application/x-truetype-font" | "font/ttf")
    ) || matches!(codec_low.as_deref(), Some("ttf"))
        || matches!(ext_low.as_deref(), Some("ttf"))
    {
        return "TrueType Font".into();
    }
    if matches!(
        mime_low.as_deref(),
        Some("application/vnd.ms-opentype" | "font/otf" | "application/font-sfnt")
    ) || matches!(codec_low.as_deref(), Some("otf"))
        || matches!(ext_low.as_deref(), Some("otf"))
    {
        return "OpenType Font".into();
    }
    if matches!(mime_low.as_deref(), Some("font/woff" | "application/font-woff"))
        || matches!(ext_low.as_deref(), Some("woff"))
    {
        return "WOFF Font".into();
    }
    if matches!(mime_low.as_deref(), Some("font/woff2"))
        || matches!(ext_low.as_deref(), Some("woff2"))
    {
        return "WOFF2 Font".into();
    }
    if let Some(ext) = ext_low {
        if !ext.is_empty() && ext.len() <= 6 {
            return ext.to_ascii_uppercase();
        }
    }
    "Attachment".into()
}

fn infer_mime_from_codec(ff_codec: Option<&str>) -> Option<String> {
    match ff_codec.map(|c| c.trim().to_ascii_lowercase()).as_deref() {
        Some("mjpeg" | "jpeg") => Some("image/jpeg".into()),
        Some("png") => Some("image/png".into()),
        Some("webp") => Some("image/webp".into()),
        Some("bmp") => Some("image/bmp".into()),
        Some("gif") => Some("image/gif".into()),
        Some("ttf") => Some("application/x-truetype-font".into()),
        Some("otf") => Some("application/vnd.ms-opentype".into()),
        _ => None,
    }
}

fn infer_cover_filename(index: u32, mime_type: Option<&str>, ff_codec: Option<&str>) -> String {
    let mime_low = mime_type.map(|m| m.trim().to_ascii_lowercase());
    let codec_low = ff_codec.map(|c| c.trim().to_ascii_lowercase());
    let ext = if matches!(mime_low.as_deref(), Some("image/png"))
        || matches!(codec_low.as_deref(), Some("png"))
    {
        "png"
    } else if matches!(mime_low.as_deref(), Some("image/webp"))
        || matches!(codec_low.as_deref(), Some("webp"))
    {
        "webp"
    } else if matches!(mime_low.as_deref(), Some("image/bmp"))
        || matches!(codec_low.as_deref(), Some("bmp"))
    {
        "bmp"
    } else if matches!(mime_low.as_deref(), Some("image/gif"))
        || matches!(codec_low.as_deref(), Some("gif"))
    {
        "gif"
    } else {
        "jpg"
    };
    if index == 0 {
        format!("cover.{ext}")
    } else {
        format!("cover_{index}.{ext}")
    }
}

fn build_attachment_tracks(
    start_index: u32,
    mkv: Option<&MkvIdentifyOutput>,
    ff: Option<&FfprobeOutput>,
) -> Vec<Track> {
    let mut out = Vec::new();

    let ff_att_streams: Vec<&FfprobeStream> = ff
        .map(|f| {
            f.streams
                .iter()
                .filter(|s| {
                    s.codec_type.as_deref() == Some("attachment")
                        || s.disposition.attached_pic == 1
                })
                .collect()
        })
        .unwrap_or_default();

    if let Some(m) = mkv {
        if !m.attachments.is_empty() {
            let mut used_ff: HashSet<usize> = HashSet::new();
            for (ord, att) in m.attachments.iter().enumerate() {
                let raw_name = att
                    .file_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let matched_ff_pos = raw_name
                    .and_then(|name| {
                        ff_att_streams.iter().enumerate().position(|(i, s)| {
                            !used_ff.contains(&i)
                                && s.tag_ci("filename")
                                    .is_some_and(|fn_tag| fn_tag.eq_ignore_ascii_case(name))
                        })
                    })
                    .or_else(|| {
                        if ord < ff_att_streams.len() && !used_ff.contains(&ord) {
                            Some(ord)
                        } else {
                            None
                        }
                    });
                let matched_ff = matched_ff_pos.map(|pos| {
                    used_ff.insert(pos);
                    ff_att_streams[pos]
                });

                let mime_type = att
                    .content_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| {
                        matched_ff
                            .and_then(|s| s.tag_ci("mimetype"))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
                    .or_else(|| {
                        matched_ff.and_then(|s| infer_mime_from_codec(s.codec_name.as_deref()))
                    });

                let attached_pic = matched_ff.is_some_and(|s| s.disposition.attached_pic == 1);
                let file_name = raw_name
                    .map(ToString::to_string)
                    .or_else(|| {
                        matched_ff
                            .and_then(|s| s.tag_ci("filename"))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
                    .unwrap_or_else(|| {
                        if is_cover_art_attachment(None, mime_type.as_deref(), attached_pic) {
                            infer_cover_filename(
                                ord as u32,
                                mime_type.as_deref(),
                                matched_ff.and_then(|s| s.codec_name.as_deref()),
                            )
                        } else {
                            format!("attachment_{}.bin", att.id)
                        }
                    });

                let is_cover_art =
                    is_cover_art_attachment(Some(&file_name), mime_type.as_deref(), attached_pic);
                let ff_codec = matched_ff.and_then(|s| s.codec_name.as_deref());
                let codec_name = attachment_codec_label(&file_name, mime_type.as_deref(), ff_codec);
                let codec_id = mime_type
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".into());
                let width = matched_ff.and_then(|s| s.width).filter(|&w| w > 0);
                let height = matched_ff.and_then(|s| s.height).filter(|&h| h > 0);
                let description = att
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);

                out.push(Track {
                    index: start_index + out.len() as u32,
                    container_track_id: Some(att.id),
                    ffprobe_stream_index: matched_ff.map(|s| s.index),
                    kind: TrackKind::Attachment,
                    codec_id,
                    codec_name,
                    language: None,
                    title: Some(file_name.clone()),
                    is_default: false,
                    is_forced: false,
                    flags: TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Attachment(AttachmentTrackDetails {
                        file_name,
                        mime_type,
                        size_bytes: att.size,
                        description,
                        is_cover_art,
                        width,
                        height,
                    }),
                    mediainfo_text: None,
                });
            }
            return out;
        }
    }

    // Case B: MP4/MOV/M4V or ffprobe-only fallback
    let mut cover_ord = 0u32;
    for stream in ff_att_streams {
        let attached_pic = stream.disposition.attached_pic == 1;
        let ff_codec = stream.codec_name.as_deref();
        let mime_type = stream
            .tag_ci("mimetype")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| infer_mime_from_codec(ff_codec));

        let raw_name = stream
            .tag_ci("filename")
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let is_cover_art = is_cover_art_attachment(raw_name, mime_type.as_deref(), attached_pic);
        let file_name = raw_name.map(ToString::to_string).unwrap_or_else(|| {
            if is_cover_art {
                let name = infer_cover_filename(cover_ord, mime_type.as_deref(), ff_codec);
                cover_ord += 1;
                name
            } else {
                format!("attachment_{}.bin", stream.index)
            }
        });

        let codec_name = attachment_codec_label(&file_name, mime_type.as_deref(), ff_codec);
        let codec_id = mime_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".into());
        let width = stream.width.filter(|&w| w > 0);
        let height = stream.height.filter(|&h| h > 0);
        let description = stream
            .tag_ci("comment")
            .or_else(|| stream.tag_ci("title"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let container_track_id = stream
            .id
            .as_deref()
            .and_then(parse_hex_or_dec_u64)
            .or(Some(stream.index as u64));

        out.push(Track {
            index: start_index + out.len() as u32,
            container_track_id,
            ffprobe_stream_index: Some(stream.index),
            kind: TrackKind::Attachment,
            codec_id,
            codec_name,
            language: None,
            title: Some(file_name.clone()),
            is_default: false,
            is_forced: false,
            flags: TrackFlagsRfc9559::default(),
            delay_ms: 0,
            bitrate_bps: None,
            details: TrackDetails::Attachment(AttachmentTrackDetails {
                file_name,
                mime_type,
                size_bytes: None,
                description,
                is_cover_art,
                width,
                height,
            }),
            mediainfo_text: None,
        });
    }

    out
}

fn build_chapters_track(
    index: u32,
    container: ContainerFormat,
    chapters: &[Chapter],
    mediainfo_text: Option<String>,
) -> Track {
    let codec_id = match container {
        ContainerFormat::Matroska | ContainerFormat::WebM => "C_MATROSKA",
        ContainerFormat::Mp4 | ContainerFormat::Mov => "C_MP4",
        _ => "C_CONTAINER",
    };
    Track {
        index,
        container_track_id: None,
        ffprobe_stream_index: None,
        kind: TrackKind::Chapters,
        codec_id: codec_id.to_string(),
        codec_name: "Chapters".to_string(),
        language: chapters.first().and_then(|c| c.language.clone()),
        title: None,
        is_default: false,
        is_forced: false,
        flags: TrackFlagsRfc9559::default(),
        delay_ms: 0,
        bitrate_bps: None,
        details: TrackDetails::Chapters(ChapterTrackDetails {
            count: chapters.len() as u32,
            format: chapter_format_label(container),
        }),
        mediainfo_text,
    }
}

fn parse_hms_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let (hms, frac_ms) = if let Some((l, r)) = trimmed.split_once('.') {
        (l, r)
    } else if let Some((l, r)) = trimmed.split_once(',') {
        (l, r)
    } else {
        (trimmed, "0")
    };
    let mut parts = hms.split(':');
    let h = parts.next()?.trim().parse::<u64>().ok()?;
    let m = parts.next()?.trim().parse::<u64>().ok()?;
    let s = parts.next()?.trim().parse::<u64>().ok()?;
    let ms_digits: String = frac_ms.chars().take_while(|c| c.is_ascii_digit()).collect();
    let ms = if ms_digits.is_empty() {
        0u64
    } else {
        let mut padded = ms_digits;
        if padded.len() > 3 {
            padded.truncate(3);
        }
        while padded.len() < 3 {
            padded.push('0');
        }
        padded.parse::<u64>().unwrap_or(0)
    };
    Some(((h * 3600) + (m * 60) + s) * 1000 + ms)
}

fn extract_xml_tag_value<'a>(chunk: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = chunk.find(&open)? + open.len();
    let end = chunk[start..].find(&close)? + start;
    Some(chunk[start..end].trim())
}

fn parse_matroska_xml_chapters(raw: &str) -> Vec<Chapter> {
    let mut out = Vec::new();
    let mut rest = raw;
    let mut idx = 0usize;
    while let Some(pos) = rest.find("<ChapterAtom") {
        let after_open = match rest[pos..].find('>') {
            Some(off) => &rest[pos + off + 1..],
            None => break,
        };
        let end = match after_open.find("</ChapterAtom>") {
            Some(off) => off,
            None => break,
        };
        let atom = &after_open[..end];
        rest = &after_open[end + "</ChapterAtom>".len()..];

        if let Some(ts) = extract_xml_tag_value(atom, "ChapterTimeStart") {
            if let Some(start_ms) = parse_hms_ms(ts) {
                idx += 1;
                let end_ms = extract_xml_tag_value(atom, "ChapterTimeEnd").and_then(parse_hms_ms);
                let title = extract_xml_tag_value(atom, "ChapterString")
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("Chapter {idx:02}"));
                let language = extract_xml_tag_value(atom, "ChapterLanguage")
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                out.push(Chapter {
                    start_ms,
                    end_ms,
                    title,
                    language,
                });
            }
        }
    }
    out
}

fn contains_ogm_chapters(raw: &str) -> bool {
    raw.lines()
        .any(|l| l.trim_start().to_ascii_uppercase().starts_with("CHAPTER01="))
}

fn parse_ogm_chapters(raw: &str) -> Vec<Chapter> {
    use std::collections::BTreeMap;
    let mut times: BTreeMap<String, u64> = BTreeMap::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let upper = k.trim().to_ascii_uppercase();
        if let Some(rest) = upper.strip_prefix("CHAPTER") {
            if let Some(num) = rest.strip_suffix("NAME") {
                names.insert(num.to_string(), v.trim().to_string());
            } else if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                if let Some(ms) = parse_hms_ms(v) {
                    times.insert(rest.to_string(), ms);
                }
            }
        }
    }

    times
        .into_iter()
        .enumerate()
        .map(|(i, (num, start_ms))| Chapter {
            start_ms,
            end_ms: None,
            title: names
                .remove(&num)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Chapter {:02}", i + 1)),
            language: None,
        })
        .collect()
}

fn parse_mediainfo_menu_chapters(menu_block: &str) -> Vec<Chapter> {
    let mut out = Vec::new();
    for line in menu_block.lines() {
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let ts_candidate = lhs.trim();
        // MediaInfo menu timestamps look like "00:00:00.000 : en:Chapter 01" or "00:00:00.000 : Chapter 01".
        if ts_candidate.len() >= 8
            && ts_candidate.chars().take(2).all(|c| c.is_ascii_digit())
            && ts_candidate.as_bytes().get(2) == Some(&b':')
        {
            if let Some(start_ms) = parse_hms_ms(ts_candidate) {
                let raw_title = rhs.trim();
                let (language, title) =
                    if let Some((maybe_lang, rest)) = raw_title.split_once(':') {
                        let lang = maybe_lang.trim();
                        if (2..=3).contains(&lang.len())
                            && lang.chars().all(|c| c.is_ascii_alphabetic())
                        {
                            (Some(lang.to_ascii_lowercase()), rest.trim().to_string())
                        } else {
                            (None, raw_title.to_string())
                        }
                    } else {
                        (None, raw_title.to_string())
                    };
                let title = if title.is_empty() {
                    format!("Chapter {:02}", out.len() + 1)
                } else {
                    title
                };
                out.push(Chapter {
                    start_ms,
                    end_ms: None,
                    title,
                    language,
                });
            }
        }
    }
    out
}

fn parse_rational(raw: &str) -> Option<Rational> {
    let (n, d) = raw.split_once('/')?;
    let num = n.trim().parse::<u32>().ok()?;
    let den = d.trim().parse::<u32>().ok()?;
    if num > 0 && den > 0 {
        Some(Rational { num, den })
    } else {
        None
    }
}

fn fps_float_to_rational(fps: f64) -> Option<Rational> {
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    if (fps - 23.976).abs() < 0.01 {
        return Some(Rational { num: 24000, den: 1001 });
    }
    if (fps - 29.97).abs() < 0.01 {
        return Some(Rational { num: 30000, den: 1001 });
    }
    if (fps - 59.94).abs() < 0.02 {
        return Some(Rational { num: 60000, den: 1001 });
    }
    if (fps - fps.round()).abs() < 0.005 {
        return Some(Rational { num: fps.round() as u32, den: 1 });
    }
    Some(Rational {
        num: (fps * 1000.0).round() as u32,
        den: 1000,
    })
}

fn parse_first_u32(text: &str) -> Option<u32> {
    let digits: String = text
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u32>().ok()
    }
}

fn parse_hex_or_dec_u64(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u64>().ok()
    }
}

fn infer_bit_depth_from_pix_fmt(pix_fmt: &str) -> Option<u8> {
    if pix_fmt.contains("12le") || pix_fmt.contains("12be") || pix_fmt.contains("p12") {
        Some(12)
    } else if pix_fmt.contains("10le") || pix_fmt.contains("10be") || pix_fmt.contains("p10") {
        Some(10)
    } else if pix_fmt.contains("yuv420p") || pix_fmt.contains("nv12") {
        Some(8)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_graph_cache_hits_and_invalidates_on_change() {
        let cache = MediaGraphCache::new();
        let path = PathBuf::from("C:\\video\\demo.mkv");
        let graph = MediaGraph {
            path: path.clone(),
            container: ContainerFormat::Matroska,
            file_size_bytes: 1234,
            duration_ms: Some(1000),
            overall_bitrate_bps: None,
            title: None,
            tracks: Vec::new(),
            chapters: Vec::new(),
            attachments_count: 0,
            probe_warnings: Vec::new(),
            mediainfo_general_text: None,
        };

        cache.insert(path.clone(), 1234, 999, graph);
        assert!(cache.get(&path, 1234, 999).is_some());
        assert!(cache.get(&path, 1235, 999).is_none());
        assert!(cache.get(&path, 1234, 1000).is_none());
    }

    #[test]
    fn sane_video_fps_rejects_mpegts_timebase() {
        assert!(is_sane_video_fps(Rational { num: 24000, den: 1001 }));
        assert!(is_sane_video_fps(Rational { num: 60, den: 1 }));
        assert!(is_sane_video_fps(Rational { num: 25, den: 1 }));
        assert!(is_sane_video_fps(Rational { num: 120, den: 1 }));
        assert!(!is_sane_video_fps(Rational { num: 90000, den: 1 }));
        assert!(!is_sane_video_fps(Rational { num: 1000, den: 1 }));
        assert!(!is_sane_video_fps(Rational { num: 0, den: 1 }));
        assert!(!is_sane_video_fps(Rational { num: 24, den: 0 }));
    }

    #[test]
    fn merge_probe_exposes_chapters_as_track() {
        let mut ff = FfprobeOutput::default();
        ff.chapters = vec![
            ffprobe::FfprobeChapter {
                start_time: Some("0.000".into()),
                end_time: Some("60.000".into()),
                tags: [("title".into(), "Intro".into())].into_iter().collect(),
            },
            ffprobe::FfprobeChapter {
                start_time: Some("60.000".into()),
                end_time: Some("180.000".into()),
                tags: [("title".into(), "Main".into())].into_iter().collect(),
            },
        ];
        let graph = merge_probe_results(
            Path::new("C:\\video\\movie.mkv"),
            ContainerFormat::Matroska,
            1000,
            Some(&ff),
            None,
            None,
            None,
            Vec::new(),
        );
        assert_eq!(graph.chapters.len(), 2);
        let ch_track = graph.tracks.iter().find(|t| t.kind == TrackKind::Chapters).unwrap();
        match &ch_track.details {
            TrackDetails::Chapters(c) => {
                assert_eq!(c.count, 2);
                assert_eq!(c.format, "Matroska XML");
            }
            other => panic!("expected Chapters details, got {other:?}"),
        }
    }

    #[test]
    fn merge_probe_exposes_mp4_cover_art_as_attachment_track() {
        let mut ff = FfprobeOutput::default();
        ff.streams.push(FfprobeStream {
            index: 2,
            codec_type: Some("video".into()),
            codec_name: Some("mjpeg".into()),
            width: Some(1000),
            height: Some(1500),
            disposition: ffprobe::FfprobeDisposition {
                default: 0,
                forced: 0,
                attached_pic: 1,
                ..Default::default()
            },
            ..Default::default()
        });
        let graph = merge_probe_results(
            Path::new("C:\\video\\movie.mp4"),
            ContainerFormat::Mp4,
            2000,
            Some(&ff),
            None,
            None,
            None,
            Vec::new(),
        );
        assert_eq!(graph.attachments_count, 1);
        let att_track = graph
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Attachment)
            .expect("cover art should be exposed as Attachment track");
        assert_eq!(att_track.ffprobe_stream_index, Some(2));
        assert_eq!(att_track.codec_name, "JPEG");
        match &att_track.details {
            TrackDetails::Attachment(a) => {
                assert!(a.is_cover_art);
                assert_eq!(a.file_name, "cover.jpg");
                assert_eq!(a.mime_type.as_deref(), Some("image/jpeg"));
                assert_eq!(a.width, Some(1000));
                assert_eq!(a.height, Some(1500));
            }
            other => panic!("expected Attachment details, got {other:?}"),
        }
    }

    #[test]
    fn merge_probe_exposes_mkv_attachments_and_cover_art() {
        let mkv = MkvIdentifyOutput {
            container: None,
            tracks: Vec::new(),
            attachments: vec![
                mkvmerge::MkvAttachment {
                    id: 1,
                    file_name: Some("cover.jpg".into()),
                    content_type: Some("image/jpeg".into()),
                    size: Some(12345),
                    description: Some("Poster".into()),
                },
                mkvmerge::MkvAttachment {
                    id: 2,
                    file_name: Some("Roboto.ttf".into()),
                    content_type: Some("application/x-truetype-font".into()),
                    size: Some(54321),
                    description: None,
                },
            ],
        };
        let graph = merge_probe_results(
            Path::new("C:\\video\\movie.mkv"),
            ContainerFormat::Matroska,
            3000,
            None,
            None,
            None,
            Some(&mkv),
            Vec::new(),
        );
        assert_eq!(graph.attachments_count, 2);
        let atts: Vec<_> = graph
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Attachment)
            .collect();
        assert_eq!(atts.len(), 2);
        assert_eq!(atts[0].container_track_id, Some(1));
        assert_eq!(atts[1].container_track_id, Some(2));
        match &atts[0].details {
            TrackDetails::Attachment(a) => {
                assert!(a.is_cover_art);
                assert_eq!(a.file_name, "cover.jpg");
                assert_eq!(a.size_bytes, Some(12345));
                assert_eq!(a.description.as_deref(), Some("Poster"));
            }
            other => panic!("expected Attachment details, got {other:?}"),
        }
        match &atts[1].details {
            TrackDetails::Attachment(a) => {
                assert!(!a.is_cover_art);
                assert_eq!(a.file_name, "Roboto.ttf");
                assert_eq!(a.size_bytes, Some(54321));
            }
            other => panic!("expected Attachment details, got {other:?}"),
        }
    }

    #[test]
    fn parse_xml_and_ogm_chapter_files() {
        let xml = r#"<Chapters><EditionEntry>
            <ChapterAtom><ChapterTimeStart>00:00:00.000</ChapterTimeStart><ChapterDisplay><ChapterString>Opening</ChapterString><ChapterLanguage>eng</ChapterLanguage></ChapterDisplay></ChapterAtom>
            <ChapterAtom><ChapterTimeStart>00:02:15.500</ChapterTimeStart><ChapterDisplay><ChapterString>Scene 1</ChapterString></ChapterDisplay></ChapterAtom>
        </EditionEntry></Chapters>"#;
        let xml_ch = parse_matroska_xml_chapters(xml);
        assert_eq!(xml_ch.len(), 2);
        assert_eq!(xml_ch[0].title, "Opening");
        assert_eq!(xml_ch[0].language.as_deref(), Some("eng"));
        assert_eq!(xml_ch[1].start_ms, 135_500);

        let ogm = "CHAPTER01=00:00:00.000\r\nCHAPTER01NAME=Start\r\nCHAPTER02=00:05:10.250\r\nCHAPTER02NAME=Middle\r\n";
        assert!(contains_ogm_chapters(ogm));
        let ogm_ch = parse_ogm_chapters(ogm);
        assert_eq!(ogm_ch.len(), 2);
        assert_eq!(ogm_ch[1].start_ms, 310_250);
        assert_eq!(ogm_ch[1].title, "Middle");
    }

    #[test]
    fn parse_hdr_info_handles_mediainfo_split_profile_and_level() {
        let json = serde_json::json!({
            "@type": "Video",
            "HDR_Format": "Dolby Vision / SMPTE ST 2094 App 4",
            "HDR_Format_Version": "1.0 / 1",
            "HDR_Format_Profile": "dvhe.08 / ",
            "HDR_Format_Level": "06 / ",
            "HDR_Format_Settings": "BL+RPU / ",
            "HDR_Format_Compression": "None / ",
            "HDR_Format_Compatibility": "HDR10 / HDR10+ Profile B",
            "extra": {
                "DolbyVision": [{ "Profile": "8" }]
            }
        });
        let mi: MediaInfoTrack = serde_json::from_value(json).unwrap();
        let hdr = parse_hdr_info(None, Some(&mi), Some("PQ"));
        let dv = hdr.dolby_vision.expect("expected Dolby Vision info");
        assert_eq!(dv.profile, DolbyVisionProfile::Profile8_1);
        assert_eq!(dv.codec_string.as_deref(), Some("dvhe.08.06"));
        assert!(hdr.has_hdr10_plus);
        assert!(hdr.is_hdr10);
    }

    #[test]
    fn parse_hdr_info_handles_split_profile7_and_profile5() {
        let p7_json = serde_json::json!({
            "@type": "Video",
            "HDR_Format": "Dolby Vision",
            "HDR_Format_Profile": "dvhe.07",
            "HDR_Format_Level": "06",
            "HDR_Format_Settings": "BL+EL+RPU / FEL",
            "HDR_Format_Compatibility": "Blu-ray"
        });
        let p7_mi: MediaInfoTrack = serde_json::from_value(p7_json).unwrap();
        let p7 = parse_hdr_info(None, Some(&p7_mi), Some("PQ"));
        let dv7 = p7.dolby_vision.expect("expected DV P7");
        assert_eq!(dv7.profile, DolbyVisionProfile::Profile7);
        assert_eq!(dv7.codec_string.as_deref(), Some("dvhe.07.06"));
        assert_eq!(dv7.enhancement_layer, Some(EnhancementLayerType::Fel));

        let p5_json = serde_json::json!({
            "@type": "Video",
            "HDR_Format": "Dolby Vision",
            "HDR_Format_Profile": "dvhe.05",
            "HDR_Format_Level": "06",
            "HDR_Format_Settings": "BL+RPU"
        });
        let p5_mi: MediaInfoTrack = serde_json::from_value(p5_json).unwrap();
        let p5 = parse_hdr_info(None, Some(&p5_mi), None);
        let dv5 = p5.dolby_vision.expect("expected DV P5");
        assert_eq!(dv5.profile, DolbyVisionProfile::Profile5);
        assert_eq!(dv5.codec_string.as_deref(), Some("dvhe.05.06"));
    }

    #[test]
    fn merge_probe_mp4_maps_mkvmerge_ids_with_gaps_and_missing_track() {
        use nexusmuxer_adapters::mkvmerge::{MkvContainer, MkvTrackProperties};

        let ff = FfprobeOutput {
            streams: vec![
                FfprobeStream {
                    index: 0,
                    id: Some("0x1".into()),
                    codec_type: Some("video".into()),
                    codec_name: Some("hevc".into()),
                    ..Default::default()
                },
                FfprobeStream {
                    index: 1,
                    id: Some("0x2".into()),
                    codec_type: Some("audio".into()),
                    codec_name: Some("eac3".into()),
                    tags: [("language".into(), "ita".into())].into_iter().collect(),
                    ..Default::default()
                },
                FfprobeStream {
                    index: 2,
                    id: Some("0x4".into()),
                    codec_type: Some("audio".into()),
                    codec_name: Some("eac3".into()),
                    tags: [("language".into(), "eng".into())].into_iter().collect(),
                    ..Default::default()
                },
                FfprobeStream {
                    index: 3,
                    id: Some("0x5".into()),
                    codec_type: Some("subtitle".into()),
                    codec_name: Some("mov_text".into()),
                    tags: [("language".into(), "ita".into())].into_iter().collect(),
                    ..Default::default()
                },
                FfprobeStream {
                    index: 4,
                    id: Some("0x6".into()),
                    codec_type: Some("subtitle".into()),
                    codec_name: Some("unknown".into()),
                    tags: [("language".into(), "fra".into())].into_iter().collect(),
                    ..Default::default()
                },
                FfprobeStream {
                    index: 5,
                    id: Some("0x7".into()),
                    codec_type: Some("subtitle".into()),
                    codec_name: Some("mov_text".into()),
                    tags: [("language".into(), "eng".into())].into_iter().collect(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mkv = MkvIdentifyOutput {
            container: Some(MkvContainer {
                recognized: Some(true),
                supported: Some(true),
                container_type: Some("MP4/QuickTime".into()),
                ..Default::default()
            }),
            tracks: vec![
                MkvTrack {
                    id: 0,
                    track_type: "video".into(),
                    codec: Some("HEVC".into()),
                    properties: MkvTrackProperties {
                        number: Some(1),
                        language: Some("und".into()),
                        ..Default::default()
                    },
                },
                MkvTrack {
                    id: 1,
                    track_type: "audio".into(),
                    codec: Some("E-AC-3".into()),
                    properties: MkvTrackProperties {
                        number: Some(2),
                        language: Some("ita".into()),
                        ..Default::default()
                    },
                },
                MkvTrack {
                    id: 2,
                    track_type: "audio".into(),
                    codec: Some("E-AC-3".into()),
                    properties: MkvTrackProperties {
                        number: Some(4),
                        language: Some("eng".into()),
                        ..Default::default()
                    },
                },
                MkvTrack {
                    id: 3,
                    track_type: "subtitles".into(),
                    codec: Some("Timed Text".into()),
                    properties: MkvTrackProperties {
                        number: Some(5),
                        language: Some("ita".into()),
                        ..Default::default()
                    },
                },
                // Track with native tkhd ID 6 is intentionally absent from mkvmerge -J.
                MkvTrack {
                    id: 4,
                    track_type: "subtitles".into(),
                    codec: Some("Timed Text".into()),
                    properties: MkvTrackProperties {
                        number: Some(7),
                        language: Some("eng".into()),
                        ..Default::default()
                    },
                },
            ],
            attachments: Vec::new(),
        };

        let graph = merge_probe_results(
            Path::new("movie.mp4"),
            ContainerFormat::Mp4,
            1_000_000,
            Some(&ff),
            None,
            None,
            Some(&mkv),
            Vec::new(),
        );

        let ids: Vec<Option<u64>> = graph.tracks.iter().map(|t| t.container_track_id).collect();
        assert_eq!(ids, vec![Some(0), Some(1), Some(2), Some(3), None, Some(4)]);
    }

    #[test]
    fn merge_probe_mp4_preserves_mediainfo_or_ffprobe_language_over_mkvmerge_und() {
        use nexusmuxer_adapters::mkvmerge::{MkvContainer, MkvTrackProperties};

        let ff = FfprobeOutput {
            streams: vec![
                FfprobeStream {
                    index: 0,
                    id: Some("0x1".into()),
                    codec_type: Some("video".into()),
                    codec_name: Some("hevc".into()),
                    ..Default::default()
                },
                FfprobeStream {
                    index: 1,
                    id: Some("0x2".into()),
                    codec_type: Some("audio".into()),
                    codec_name: Some("eac3".into()),
                    tags: [("language".into(), "ita".into())].into_iter().collect(),
                    ..Default::default()
                },
                FfprobeStream {
                    index: 2,
                    id: Some("0x3".into()),
                    codec_type: Some("subtitle".into()),
                    codec_name: Some("mov_text".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mi_sub: MediaInfoTrack = serde_json::from_value(serde_json::json!({
            "@type": "Text",
            "ID": "3",
            "StreamOrder": "2",
            "Format": "Timed Text",
            "CodecID": "tx3g",
            "Language": "en"
        }))
        .unwrap();
        let mi = MediaInfoOutput {
            media: Some(mediainfo::MediaInfoMedia {
                track: vec![mi_sub],
            }),
        };

        let mkv = MkvIdentifyOutput {
            container: Some(MkvContainer {
                recognized: Some(true),
                supported: Some(true),
                container_type: Some("MP4/QuickTime".into()),
                ..Default::default()
            }),
            tracks: vec![
                MkvTrack {
                    id: 0,
                    track_type: "video".into(),
                    codec: Some("HEVC".into()),
                    properties: MkvTrackProperties {
                        number: Some(1),
                        language: Some("und".into()),
                        ..Default::default()
                    },
                },
                MkvTrack {
                    id: 1,
                    track_type: "audio".into(),
                    codec: Some("E-AC-3".into()),
                    properties: MkvTrackProperties {
                        number: Some(2),
                        language: Some("und".into()),
                        ..Default::default()
                    },
                },
                MkvTrack {
                    id: 2,
                    track_type: "subtitles".into(),
                    codec: Some("Timed Text".into()),
                    properties: MkvTrackProperties {
                        number: Some(3),
                        language: Some("und".into()),
                        ..Default::default()
                    },
                },
            ],
            attachments: Vec::new(),
        };

        let graph = merge_probe_results(
            Path::new("movie.mp4"),
            ContainerFormat::Mp4,
            1_000_000,
            Some(&ff),
            Some(&mi),
            None,
            Some(&mkv),
            Vec::new(),
        );

        assert_eq!(graph.tracks[0].language.as_deref(), Some("und"));
        assert_eq!(graph.tracks[1].language.as_deref(), Some("ita"));
        assert_eq!(graph.tracks[2].language.as_deref(), Some("en"));
    }
}