use crate::presets::{CustomPresetStore, PresetError, RuleEngine};
use crate::scratch::{normalize_path_key, resolve_unique_dir_path, resolve_unique_file_path};
use nexusmuxer_protocol::{BatchFileEntry, BatchScanResult, ContainerFormat};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use thiserror::Error;

const DEFAULT_VIDEO_EXTENSIONS: &[&str] = &["mkv", "mp4", "mov", "ts", "m2ts", "webm"];

#[derive(Debug, Error)]
pub enum BatchError {
    #[error("Input directory does not exist or is invalid: {0}")]
    InvalidInputDir(PathBuf),

    #[error("Preset error: {0}")]
    Preset(#[from] PresetError),

    #[error("Directory scan I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub struct BatchScanner;

impl BatchScanner {
    /// Scans a directory (optionally recursively), filters supported video files,
    /// and computes suggested output paths while preserving the subdirectory structure.
    pub fn scan(
        input_dir: &Path,
        output_dir: &Path,
        preset_id: &str,
        recursive: bool,
        extensions: Option<&[String]>,
        custom_store: &CustomPresetStore,
    ) -> Result<BatchScanResult, BatchError> {
        Self::scan_with_reserved(
            input_dir,
            output_dir,
            preset_id,
            recursive,
            extensions,
            custom_store,
            &HashSet::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn scan_with_reserved(
        input_dir: &Path,
        output_dir: &Path,
        preset_id: &str,
        recursive: bool,
        extensions: Option<&[String]>,
        custom_store: &CustomPresetStore,
        initial_reserved: &HashSet<String>,
    ) -> Result<BatchScanResult, BatchError> {
        if !input_dir.is_dir() {
            return Err(BatchError::InvalidInputDir(input_dir.to_path_buf()));
        }

        let Some(preset_info) = RuleEngine::find_preset_info(preset_id, custom_store) else {
            return Err(BatchError::Preset(PresetError::UnknownPreset(
                preset_id.to_string(),
            )));
        };

        let allowed_exts: Vec<String> = match extensions {
            Some(list) if !list.is_empty() => list
                .iter()
                .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect(),
            _ => DEFAULT_VIDEO_EXTENSIONS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        };

        let target_ext = output_extension_for_preset(preset_id, custom_store);

        let mut raw_files: Vec<PathBuf> = Vec::new();
        collect_files(input_dir, recursive, &allowed_exts, &mut raw_files)?;
        raw_files.sort();

        let mut items = Vec::with_capacity(raw_files.len());
        let mut total_size_bytes: u64 = 0;
        let mut reserved = initial_reserved.clone();

        for input_path in raw_files {
            let rel = input_path
                .strip_prefix(input_dir)
                .unwrap_or(&input_path)
                .to_path_buf();
            let file_size_bytes = std::fs::metadata(&input_path)
                .map(|m| m.len())
                .unwrap_or(0);
            total_size_bytes = total_size_bytes.saturating_add(file_size_bytes);

            let raw_out =
                build_batch_output_path(output_dir, &rel, preset_info.is_demux, target_ext);
            let suggested_output_path = if preset_info.is_demux {
                resolve_unique_dir_path(&raw_out, &reserved)
            } else {
                resolve_unique_file_path(&raw_out, &reserved)
            };
            reserved.insert(normalize_path_key(&suggested_output_path));

            items.push(BatchFileEntry {
                input_path,
                relative_path: rel,
                file_size_bytes,
                suggested_output_path,
            });
        }

        Ok(BatchScanResult {
            input_dir: input_dir.to_path_buf(),
            output_dir: output_dir.to_path_buf(),
            preset_id: preset_id.to_string(),
            recursive,
            total_size_bytes,
            items,
        })
    }
}

fn collect_files(
    dir: &Path,
    recursive: bool,
    allowed_exts: &[String],
    out: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect_files(&path, true, allowed_exts, out)?;
            }
            continue;
        }
        if !path.is_file() {
            continue;
        }
        // Ignore temporary `.part.*` files
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(".part."))
        {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let low = ext.to_ascii_lowercase();
        if allowed_exts.iter().any(|a| a == &low) {
            out.push(path);
        }
    }
    Ok(())
}

fn output_extension_for_preset(preset_id: &str, store: &CustomPresetStore) -> &'static str {
    match preset_id {
        "universal_mp4_dv" => "mp4",
        _ => {
            if let Some(custom) = store.get(preset_id) {
                match custom.target_container.unwrap_or(ContainerFormat::Matroska) {
                    ContainerFormat::Mp4 => "mp4",
                    ContainerFormat::Mov => "mov",
                    ContainerFormat::MpegTs => "ts",
                    ContainerFormat::M2ts => "m2ts",
                    ContainerFormat::WebM => "webm",
                    _ => "mkv",
                }
            } else {
                "mkv"
            }
        }
    }
}

fn build_batch_output_path(
    output_dir: &Path,
    rel_input: &Path,
    is_demux: bool,
    target_ext: &str,
) -> PathBuf {
    let parent = rel_input.parent().unwrap_or_else(|| Path::new(""));
    let stem = rel_input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");

    if is_demux {
        output_dir.join(parent).join(stem)
    } else {
        output_dir
            .join(parent)
            .join(format!("{stem}.{target_ext}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_recursive_series_folder_and_preserves_structure() {
        let root = std::env::temp_dir().join(format!(
            "nexmux_batch_ut_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let s01 = root.join("Season 01");
        std::fs::create_dir_all(&s01).unwrap();
        std::fs::write(s01.join("ep01.mkv"), b"12345").unwrap();
        std::fs::write(s01.join("ep02.mkv"), b"1234567890").unwrap();
        std::fs::write(s01.join("ep03.part.mkv"), b"temp").unwrap();
        std::fs::write(s01.join("readme.txt"), b"ignore").unwrap();

        let out_dir = root.join("out");
        let store = CustomPresetStore::with_dir(root.join("presets"));

        let mp4_res =
            BatchScanner::scan(&root, &out_dir, "universal_mp4_dv", true, None, &store)
                .expect("Batch scan should succeed");

        assert_eq!(mp4_res.items.len(), 2);
        assert_eq!(mp4_res.total_size_bytes, 15);
        assert!(mp4_res.items[0]
            .suggested_output_path
            .ends_with(Path::new("Season 01").join("ep01.mp4")));

        let demux_res =
            BatchScanner::scan(&root, &out_dir, "pure_demux_all", true, None, &store).unwrap();
        assert!(demux_res.items[0]
            .suggested_output_path
            .ends_with(Path::new("Season 01").join("ep01")));

        let demux_res =
            BatchScanner::scan(&root, &out_dir, "pure_demux_all", true, None, &store).unwrap();
        assert!(demux_res.items[0]
            .suggested_output_path
            .ends_with(Path::new("Season 01").join("ep01")));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn batch_scan_resolves_existing_and_intra_batch_collisions() {
        let root = std::env::temp_dir().join(format!(
            "nexmux_batch_col_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let in_dir = root.join("in");
        let out_dir = root.join("out");
        std::fs::create_dir_all(&in_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        std::fs::write(in_dir.join("ep01.mkv"), b"1").unwrap();
        std::fs::write(in_dir.join("ep01.mp4"), b"2").unwrap();
        std::fs::write(out_dir.join("ep01.mp4"), b"existing").unwrap();

        let store = CustomPresetStore::with_dir(root.join("presets"));
        let res = BatchScanner::scan(&in_dir, &out_dir, "universal_mp4_dv", false, None, &store)
            .expect("Batch scan should succeed");

        assert_eq!(res.items.len(), 2);
        assert_eq!(res.items[0].suggested_output_path, out_dir.join("ep01_2.mp4"));
        assert_eq!(res.items[1].suggested_output_path, out_dir.join("ep01_3.mp4"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
