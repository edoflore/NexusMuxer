#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Unified representation of a media file (container or standalone component)
/// built by combining MediaInfo, ffprobe, and mkvmerge -J.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MediaGraph {
    pub path: PathBuf,
    pub container: ContainerFormat,
    pub file_size_bytes: u64,
    pub duration_ms: Option<u64>,
    pub overall_bitrate_bps: Option<u64>,
    pub title: Option<String>,
    pub tracks: Vec<Track>,
    pub chapters: Vec<Chapter>,
    pub attachments_count: u32,
    pub probe_warnings: Vec<String>,
    /// "General" text section produced by MediaInfo (standard text format).
    #[serde(default)]
    pub mediainfo_general_text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContainerFormat {
    // Media containers
    Matroska,
    WebM,
    Mp4,
    Mov,
    MpegTs,
    M2ts,
    Avi,
    MpegPs,
    BlurayPlaylist,

    // Elementary streams and standalone files (demux inputs/outputs)
    RawHevc,
    RawAvc,
    RawAv1,
    RawAudio,
    SubtitleFile,
    DolbyVisionRpu,
    Hdr10PlusJson,
    ChaptersFile,
    AttachmentFile,

    Unknown,
}

impl ContainerFormat {
    /// True if the format is a multi-track container.
    pub fn is_container(self) -> bool {
        matches!(
            self,
            ContainerFormat::Matroska
                | ContainerFormat::WebM
                | ContainerFormat::Mp4
                | ContainerFormat::Mov
                | ContainerFormat::MpegTs
                | ContainerFormat::M2ts
                | ContainerFormat::Avi
                | ContainerFormat::MpegPs
                | ContainerFormat::BlurayPlaylist
        )
    }

    /// True if the file is a standalone component (raw bitstream, audio, subtitle, or metadata).
    pub fn is_standalone_component(self) -> bool {
        matches!(
            self,
            ContainerFormat::RawHevc
                | ContainerFormat::RawAvc
                | ContainerFormat::RawAv1
                | ContainerFormat::RawAudio
                | ContainerFormat::SubtitleFile
                | ContainerFormat::DolbyVisionRpu
                | ContainerFormat::Hdr10PlusJson
                | ContainerFormat::ChaptersFile
                | ContainerFormat::AttachmentFile
        )
    }
}

fn default_flag_enabled() -> bool {
    true
}

/// Matroska v4 / RFC 9559 accessibility and track flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TrackFlagsRfc9559 {
    #[serde(default)]
    pub commentary: bool,
    #[serde(default)]
    pub hearing_impaired: bool,
    #[serde(default)]
    pub visual_impaired: bool,
    #[serde(default)]
    pub text_descriptions: bool,
    #[serde(default)]
    pub original: bool,
    #[serde(default = "default_flag_enabled")]
    pub enabled: bool,
}

impl Default for TrackFlagsRfc9559 {
    fn default() -> Self {
        Self {
            commentary: false,
            hearing_impaired: false,
            visual_impaired: false,
            text_descriptions: false,
            original: false,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Track {
    /// Normalized internal NexusMuxer index (0-based).
    pub index: u32,
    /// Container-specific track ID (e.g. mkvmerge track ID or TS PID).
    pub container_track_id: Option<u64>,
    pub ffprobe_stream_index: Option<u32>,
    pub kind: TrackKind,
    pub codec_id: String,
    pub codec_name: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    #[serde(default)]
    pub flags: TrackFlagsRfc9559,
    pub delay_ms: i64,
    pub bitrate_bps: Option<u64>,
    pub details: TrackDetails,
    /// Expanded technical details for this track in MediaInfo text format.
    #[serde(default)]
    pub mediainfo_text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
    Chapters,
    Attachment,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TrackDetails {
    Video(VideoTrackDetails),
    Audio(AudioTrackDetails),
    Subtitle(SubtitleTrackDetails),
    Chapters(ChapterTrackDetails),
    Attachment(AttachmentTrackDetails),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct VideoTrackDetails {
    pub width: u32,
    pub height: u32,
    pub frame_rate: Option<Rational>,
    pub bit_depth: Option<u8>,
    pub color_primaries: Option<String>,
    pub transfer_characteristics: Option<String>,
    pub matrix_coefficients: Option<String>,
    pub hdr: HdrInfo,
}

/// Exact rational fraction to avoid rounding errors (e.g. 24000/1001).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Rational {
    pub num: u32,
    pub den: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HdrInfo {
    pub is_hdr10: bool,
    pub is_hlg: bool,
    pub has_hdr10_plus: bool,
    pub max_cll: Option<u32>,
    pub max_fall: Option<u32>,
    pub mastering_display: Option<String>,
    pub dolby_vision: Option<DolbyVisionInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DolbyVisionInfo {
    pub profile: DolbyVisionProfile,
    /// E.g. "dvhe.07.06", "dvhe.08.06".
    pub codec_string: Option<String>,
    /// Distinguishes MEL vs FEL for UHD Blu-ray Profile 7.
    pub enhancement_layer: Option<EnhancementLayerType>,
    pub has_rpu: bool,
    pub bl_signal_compatibility_id: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DolbyVisionProfile {
    Profile4,
    Profile5,
    Profile7,
    Profile8_1,
    Profile8_2,
    Profile8_4,
    Other(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EnhancementLayerType {
    Mel,
    Fel,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AudioTrackDetails {
    pub channels: u8,
    pub channel_layout: Option<String>,
    pub sample_rate_hz: Option<u32>,
    pub is_lossless: bool,
    pub has_atmos: bool,
    pub has_dts_x: bool,
    pub dialnorm_db: Option<i8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SubtitleTrackDetails {
    pub is_graphical: bool,
    pub format: SubtitleFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SubtitleFormat {
    Srt,
    Ass,
    Pgs,
    VobSub,
    WebVtt,
    Ttxt,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ChapterTrackDetails {
    pub count: u32,
    /// E.g. "Matroska XML", "OGM Text", "MP4 / QuickTime", "FFmpeg Metadata".
    pub format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AttachmentTrackDetails {
    pub file_name: String,
    pub mime_type: Option<String>,
    pub size_bytes: Option<u64>,
    pub description: Option<String>,
    pub is_cover_art: bool,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Chapter {
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub title: String,
    pub language: Option<String>,
}