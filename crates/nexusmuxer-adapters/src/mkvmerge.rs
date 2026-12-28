use crate::error::AdapterError;
use nexusmuxer_protocol::ToolKind;
use serde::Deserialize;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MkvIdentifyOutput {
    #[serde(default)]
    pub container: Option<MkvContainer>,
    #[serde(default)]
    pub tracks: Vec<MkvTrack>,
    #[serde(default)]
    pub attachments: Vec<MkvAttachment>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MkvContainer {
    pub recognized: Option<bool>,
    pub supported: Option<bool>,
    #[serde(rename = "type")]
    pub container_type: Option<String>,
    #[serde(default)]
    pub properties: MkvContainerProperties,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MkvContainerProperties {
    pub title: Option<String>,
    pub duration: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MkvTrack {
    pub id: u64,
    #[serde(rename = "type")]
    pub track_type: String,
    pub codec: Option<String>,
    #[serde(default)]
    pub properties: MkvTrackProperties,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MkvTrackProperties {
    pub codec_id: Option<String>,
    pub number: Option<u64>,
    pub language: Option<String>,
    pub language_ietf: Option<String>,
    pub track_name: Option<String>,
    pub default_track: Option<bool>,
    pub forced_track: Option<bool>,
    #[serde(default)]
    pub flag_commentary: Option<bool>,
    #[serde(default)]
    pub flag_hearing_impaired: Option<bool>,
    #[serde(default)]
    pub flag_visual_impaired: Option<bool>,
    #[serde(default)]
    pub flag_text_descriptions: Option<bool>,
    #[serde(default)]
    pub flag_original: Option<bool>,
    #[serde(default)]
    pub enabled_track: Option<bool>,
    pub minimum_timestamp: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MkvAttachment {
    pub id: u64,
    pub file_name: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub description: Option<String>,
}

pub async fn identify(mkvmerge_bin: &Path, target: &Path) -> Result<MkvIdentifyOutput, AdapterError> {
    let mut cmd = Command::new(mkvmerge_bin);
    cmd.args(["--ui-language", "en", "-J"]).arg(target);

    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| AdapterError::Timeout {
            tool: ToolKind::MkvMerge,
        })?
        .map_err(|source| AdapterError::SpawnFailed {
            tool: ToolKind::MkvMerge,
            source,
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let msg = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            stdout.trim().to_string()
        };
        return Err(AdapterError::NonZeroExit {
            tool: ToolKind::MkvMerge,
            code: output.status.code(),
            stderr: msg,
        });
    }

    serde_json::from_slice(&output.stdout).map_err(|source| AdapterError::InvalidJson {
        tool: ToolKind::MkvMerge,
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_mp4_track_id_and_number_with_gaps() {
        let json = r#"{
            "container": {
                "recognized": true,
                "supported": true,
                "type": "MP4/QuickTime"
            },
            "tracks": [
                { "id": 0, "type": "video", "codec": "HEVC", "properties": { "number": 1, "language": "und" } },
                { "id": 1, "type": "audio", "codec": "E-AC-3", "properties": { "number": 4, "language": "ita" } },
                { "id": 2, "type": "subtitles", "codec": "Timed Text", "properties": { "number": 6, "language": "ita" } }
            ],
            "attachments": []
        }"#;
        let parsed: MkvIdentifyOutput = serde_json::from_str(json).expect("valid mkvmerge JSON");
        assert_eq!(parsed.tracks.len(), 3);
        assert_eq!(parsed.tracks[0].id, 0);
        assert_eq!(parsed.tracks[0].properties.number, Some(1));
        assert_eq!(parsed.tracks[1].id, 1);
        assert_eq!(parsed.tracks[1].properties.number, Some(4));
        assert_eq!(parsed.tracks[2].id, 2);
        assert_eq!(parsed.tracks[2].properties.number, Some(6));
    }
}