use crate::error::AdapterError;
use nexusmuxer_protocol::ToolKind;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FfprobeOutput {
    #[serde(default)]
    pub format: Option<FfprobeFormat>,
    #[serde(default)]
    pub streams: Vec<FfprobeStream>,
    #[serde(default)]
    pub chapters: Vec<FfprobeChapter>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FfprobeFormat {
    pub format_name: Option<String>,
    pub duration: Option<String>,
    pub size: Option<String>,
    pub bit_rate: Option<String>,
    #[serde(default)]
    pub tags: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FfprobeStream {
    pub index: u32,
    pub id: Option<String>,
    pub codec_type: Option<String>,
    pub codec_name: Option<String>,
    pub codec_long_name: Option<String>,
    pub codec_tag_string: Option<String>,
    pub profile: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub r_frame_rate: Option<String>,
    pub avg_frame_rate: Option<String>,
    pub pix_fmt: Option<String>,
    pub bits_per_raw_sample: Option<String>,
    pub color_primaries: Option<String>,
    pub color_transfer: Option<String>,
    pub color_space: Option<String>,
    pub channels: Option<u32>,
    pub channel_layout: Option<String>,
    pub sample_rate: Option<String>,
    pub bit_rate: Option<String>,
    pub start_time: Option<String>,
    #[serde(default)]
    pub disposition: FfprobeDisposition,
    #[serde(default)]
    pub tags: HashMap<String, String>,
    #[serde(default)]
    pub side_data_list: Vec<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FfprobeDisposition {
    #[serde(default)]
    pub default: i32,
    #[serde(default)]
    pub forced: i32,
    #[serde(default)]
    pub comment: i32,
    #[serde(default)]
    pub hearing_impaired: i32,
    #[serde(default)]
    pub visual_impaired: i32,
    #[serde(default)]
    pub descriptions: i32,
    #[serde(default)]
    pub original: i32,
    #[serde(default)]
    pub attached_pic: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FfprobeChapter {
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    #[serde(default)]
    pub tags: HashMap<String, String>,
}

impl FfprobeStream {
    pub fn tag_ci(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl FfprobeFormat {
    pub fn tag_ci(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub async fn probe(ffprobe_bin: &Path, target: &Path) -> Result<FfprobeOutput, AdapterError> {
    let mut cmd = Command::new(ffprobe_bin);
    cmd.args([
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        "-show_chapters",
    ])
    .arg(target);

    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| AdapterError::Timeout {
            tool: ToolKind::Ffprobe,
        })?
        .map_err(|source| AdapterError::SpawnFailed {
            tool: ToolKind::Ffprobe,
            source,
        })?;

    if !output.status.success() {
        return Err(AdapterError::NonZeroExit {
            tool: ToolKind::Ffprobe,
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    serde_json::from_slice(&output.stdout).map_err(|source| AdapterError::InvalidJson {
        tool: ToolKind::Ffprobe,
        source,
    })
}