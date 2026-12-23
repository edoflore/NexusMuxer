use crate::error::AdapterError;
use nexusmuxer_protocol::ToolKind;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MediaInfoOutput {
    pub media: Option<MediaInfoMedia>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MediaInfoMedia {
    #[serde(default)]
    pub track: Vec<MediaInfoTrack>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MediaInfoTrack {
    #[serde(rename = "@type")]
    pub track_type: String,
    #[serde(flatten)]
    pub fields: HashMap<String, Value>,
}

impl MediaInfoTrack {
    /// Retrieves a field as a string from either the root level or inside `extra`.
    pub fn get_str(&self, key: &str) -> Option<String> {
        if let Some(v) = self.fields.get(key) {
            if let Some(s) = value_to_string(v) {
                return Some(s);
            }
        }
        if let Some(Value::Object(extra)) = self.fields.get("extra") {
            if let Some(v) = extra.get(key) {
                if let Some(s) = value_to_string(v) {
                    return Some(s);
                }
            }
        }
        None
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        self.get_str(key)?.trim().parse::<f64>().ok().map(|v| v.round() as u32)
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get_str(key)?.trim().parse::<f64>().ok().map(|v| v.round() as u64)
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get_str(key)?.trim().parse::<f64>().ok()
    }

    pub fn get_bool_yes(&self, key: &str) -> Option<bool> {
        match self.get_str(key)?.trim().to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" => Some(true),
            "no" | "false" | "0" => Some(false),
            _ => None,
        }
    }
}

fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub async fn probe(mediainfo_bin: &Path, target: &Path) -> Result<MediaInfoOutput, AdapterError> {
    let mut cmd = Command::new(mediainfo_bin);
    cmd.arg("--Output=JSON").arg(target);

    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| AdapterError::Timeout {
            tool: ToolKind::MediaInfoCli,
        })?
        .map_err(|source| AdapterError::SpawnFailed {
            tool: ToolKind::MediaInfoCli,
            source,
        })?;

    if !output.status.success() {
        return Err(AdapterError::NonZeroExit {
            tool: ToolKind::MediaInfoCli,
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    serde_json::from_slice(&output.stdout).map_err(|source| AdapterError::InvalidJson {
        tool: ToolKind::MediaInfoCli,
        source,
    })
}

#[derive(Debug, Clone, Default)]
pub struct MediaInfoTextSections {
    pub general: Option<String>,
    pub videos: Vec<String>,
    pub audios: Vec<String>,
    pub texts: Vec<String>,
    pub menus: Vec<String>,
}

/// Parses standard `MediaInfo.exe` text output while preserving exact spacing,
/// alignment, and sub-block indentation (e.g. Dolby Vision metadata).
pub fn parse_mediainfo_text(raw: &str) -> MediaInfoTextSections {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut sections = MediaInfoTextSections::default();
    let mut current: Vec<&str> = Vec::new();

    let flush_block = |lines: &mut Vec<&str>, out: &mut MediaInfoTextSections| {
        if lines.is_empty() {
            return;
        }
        let header = lines[0].trim();
        let block = lines.join("\n");
        if header == "General" {
            if out.general.is_none() {
                out.general = Some(block);
            }
        } else if header == "Video" || header.starts_with("Video #") {
            out.videos.push(block);
        } else if header == "Audio" || header.starts_with("Audio #") {
            out.audios.push(block);
        } else if header == "Text" || header.starts_with("Text #") {
            out.texts.push(block);
        } else if header == "Menu" || header.starts_with("Menu #") {
            out.menus.push(block);
        }
        lines.clear();
    };

    for line in normalized.lines() {
        if line.trim().is_empty() {
            flush_block(&mut current, &mut sections);
        } else {
            current.push(line);
        }
    }
    flush_block(&mut current, &mut sections);

    sections
}

/// Runs `MediaInfo.exe <target>` in standard text format to obtain all expanded fields
/// (including Dolby Vision CM/DM metadata, Mastering Display, etc.).
pub async fn probe_text(
    mediainfo_bin: &Path,
    target: &Path,
) -> Result<MediaInfoTextSections, AdapterError> {
    let mut cmd = Command::new(mediainfo_bin);
    cmd.arg(target);

    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| AdapterError::Timeout {
            tool: ToolKind::MediaInfoCli,
        })?
        .map_err(|source| AdapterError::SpawnFailed {
            tool: ToolKind::MediaInfoCli,
            source,
        })?;

    if !output.status.success() {
        return Err(AdapterError::NonZeroExit {
            tool: ToolKind::MediaInfoCli,
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_mediainfo_text(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mediainfo_standard_text_sections_preserving_indentation() {
        let sample = concat!(
            "General\r\n",
            "Unique ID                                : 162930735307933796048710064288234742851\r\n",
            "Format                                   : Matroska\r\n",
            "\r\n",
            "Video\r\n",
            "ID                                       : 1\r\n",
            "Format                                   : HEVC\r\n",
            "Dolby Vision                             : Yes\r\n",
            " Profile                                 : 8\r\n",
            " Bit depth                               : 10 (BL) / 12 bits (VDR)\r\n",
            "\r\n",
            "Audio #1\r\n",
            "ID                                       : 2\r\n",
            "Format                                   : DTS XLL\r\n",
            "\r\n",
            "Audio #2\r\n",
            "ID                                       : 3\r\n",
            "Format                                   : DTS\r\n",
            "\r\n",
            "Text #1\r\n",
            "ID                                       : 5\r\n",
            "Format                                   : PGS\r\n",
        );

        let parsed = parse_mediainfo_text(sample);
        let gen = parsed.general.expect("Expected General section");
        assert!(gen.starts_with("General\nUnique ID"));
        assert_eq!(parsed.videos.len(), 1);
        assert!(parsed.videos[0].contains("\n Profile                                 : 8"));
        assert_eq!(parsed.audios.len(), 2);
        assert!(parsed.audios[1].starts_with("Audio #2\n"));
        assert_eq!(parsed.texts.len(), 1);
        assert!(parsed.texts[0].contains("Format                                   : PGS"));
    }
}