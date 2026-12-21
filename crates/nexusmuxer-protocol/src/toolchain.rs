#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Ffmpeg,
    Ffprobe,
    MkvMerge,
    MkvExtract,
    MkvPropEdit,
    Mp4Box,
    TsMuxer,
    DoviTool,
    Hdr10PlusTool,
    MediaInfoCli,
    MediaInfoDll,
    NvEncC,
    QsvEncC,
    VceEncC,
    SubtitleEdit,
    VsPipe,
    FelBaker,
    Ffms2,
}

impl ToolKind {
    pub const ALL: &'static [ToolKind] = &[
        ToolKind::Ffmpeg,
        ToolKind::Ffprobe,
        ToolKind::MkvMerge,
        ToolKind::MkvExtract,
        ToolKind::MkvPropEdit,
        ToolKind::Mp4Box,
        ToolKind::TsMuxer,
        ToolKind::DoviTool,
        ToolKind::Hdr10PlusTool,
        ToolKind::MediaInfoCli,
        ToolKind::MediaInfoDll,
        ToolKind::NvEncC,
        ToolKind::QsvEncC,
        ToolKind::VceEncC,
        ToolKind::SubtitleEdit,
        ToolKind::VsPipe,
        ToolKind::FelBaker,
        ToolKind::Ffms2,
    ];

    pub fn windows_filename(self) -> &'static str {
        match self {
            ToolKind::Ffmpeg => "ffmpeg.exe",
            ToolKind::Ffprobe => "ffprobe.exe",
            ToolKind::MkvMerge => "mkvmerge.exe",
            ToolKind::MkvExtract => "mkvextract.exe",
            ToolKind::MkvPropEdit => "mkvpropedit.exe",
            ToolKind::Mp4Box => "MP4Box.exe",
            ToolKind::TsMuxer => "tsMuxeR.exe",
            ToolKind::DoviTool => "dovi_tool.exe",
            ToolKind::Hdr10PlusTool => "hdr10plus_tool.exe",
            ToolKind::MediaInfoCli => "MediaInfo.exe",
            ToolKind::MediaInfoDll => "MediaInfo.dll",
            ToolKind::NvEncC => "NVEncC64.exe",
            ToolKind::QsvEncC => "QSVEncC64.exe",
            ToolKind::VceEncC => "VCEEncC64.exe",
            ToolKind::SubtitleEdit => "seconv.exe",
            ToolKind::VsPipe => "vspipe.exe",
            ToolKind::FelBaker => "felbaker.dll",
            ToolKind::Ffms2 => "ffms2.dll",
        }
    }

    /// Dedicated subdirectory inside `tools\` for packages that ship their own DLLs.
    pub fn isolated_subdir(self) -> Option<&'static str> {
        match self {
            ToolKind::Ffmpeg | ToolKind::Ffprobe => Some("ffmpeg"),
            ToolKind::Mp4Box => Some("gpac"),
            ToolKind::NvEncC => Some("nvencc"),
            ToolKind::QsvEncC => Some("qsvencc"),
            ToolKind::VceEncC => Some("vceencc"),
            ToolKind::SubtitleEdit => Some("subtitleedit"),
            ToolKind::VsPipe => Some("vs/Lib/site-packages/vapoursynth"),
            ToolKind::FelBaker | ToolKind::Ffms2 => Some("vs/plugins"),
            _ => None,
        }
    }

    pub fn is_library(self) -> bool {
        matches!(
            self,
            ToolKind::MediaInfoDll | ToolKind::FelBaker | ToolKind::Ffms2
        )
    }

    /// True for hybrid GUI/CLI Windows binaries that must not be queried with `--version`
    /// to avoid triggering modal dialogs during availability checks.
    pub fn skip_version_spawn(self) -> bool {
        matches!(
            self,
            ToolKind::MediaInfoDll | ToolKind::FelBaker | ToolKind::Ffms2
        )
    }

    /// Indicates whether the tool is required for core remuxing and Dolby Vision features.
    pub fn is_required_core(self) -> bool {
        matches!(
            self,
            ToolKind::Ffmpeg
                | ToolKind::Ffprobe
                | ToolKind::MkvMerge
                | ToolKind::MkvExtract
                | ToolKind::DoviTool
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolSource {
    Override,
    PortableDir,
    LocalAppData,
    SystemPath,
    Missing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ToolBinaryInfo {
    pub kind: ToolKind,
    pub filename: String,
    pub required_core: bool,
    pub available: bool,
    pub source: ToolSource,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ToolchainStatus {
    pub core_ready: bool,
    pub search_dirs: Vec<PathBuf>,
    pub tools: Vec<ToolBinaryInfo>,
}