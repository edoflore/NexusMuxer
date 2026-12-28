use crate::autonamer::normalize_bcp47_tag;
use crate::inspector::{MediaGraphCache, MediaInspector};
use crate::scratch::ScratchManager;
use nexusmuxer_protocol::{
    ContainerFormat, MkvHeaderPatchResult, MkvHeaderPatchSpec, MkvPatchTrackEdit, ToolKind,
    TrackFlagsOverride, TrackKind,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum MkvPatchError {
    #[error("mkvpropedit.exe not found in toolchain")]
    MissingTool,

    #[error("Target file does not exist: {0}")]
    TargetNotFound(PathBuf),

    #[error("In-place header patching is only supported for Matroska (.mkv/.mka/.mks) and WebM (.webm) files")]
    UnsupportedContainer,

    #[error("No header changes were requested")]
    EmptyPatch,

    #[error("Snapshot not found: {0}")]
    SnapshotNotFound(String),

    #[error("Failed to execute mkvpropedit: {0}")]
    ExecFailed(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Failed to inspect patched file: {0}")]
    Inspect(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HeaderPatchSnapshot {
    snapshot_id: String,
    target_path: PathBuf,
    original_title: Option<String>,
    tracks: Vec<SnapshotTrackState>,
    original_chapters_xml: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotTrackState {
    selector: String,
    source_track_index: u32,
    title: Option<String>,
    language: Option<String>,
    is_default: bool,
    is_forced: bool,
    flags: nexusmuxer_protocol::TrackFlagsRfc9559,
}

fn bool_01(v: bool) -> &'static str {
    if v { "1" } else { "0" }
}

fn edit_has_changes(e: &MkvPatchTrackEdit) -> bool {
    e.clear_title
        || e.set_title.is_some()
        || e.set_language_ietf.is_some()
        || e.set_default.is_some()
        || e.set_forced.is_some()
        || !e.set_flags.is_empty()
}

/// Builds the exact `mkvpropedit` CLI argument vector (excluding the executable itself).
pub fn build_mkvpropedit_args(spec: &MkvHeaderPatchSpec) -> Result<Vec<String>, MkvPatchError> {
    let mut args = vec![
        "--ui-language".to_string(),
        "en".to_string(),
        spec.target_path.display().to_string(),
    ];
    let mut change_count = 0usize;

    if spec.clear_segment_title {
        args.extend(["--edit".into(), "info".into(), "--delete".into(), "title".into()]);
        change_count += 1;
    } else if let Some(title) = &spec.segment_title {
        args.extend([
            "--edit".into(),
            "info".into(),
            "--set".into(),
            format!("title={title}"),
        ]);
        change_count += 1;
    }

    for edit in &spec.track_edits {
        if !edit_has_changes(edit) {
            continue;
        }
        args.extend(["--edit".into(), format!("track:{}", edit.selector)]);
        if edit.clear_title {
            args.extend(["--delete".into(), "name".into()]);
            change_count += 1;
        } else if let Some(title) = &edit.set_title {
            args.extend(["--set".into(), format!("name={title}")]);
            change_count += 1;
        }
        if let Some(lang) = &edit.set_language_ietf {
            let norm = normalize_bcp47_tag(lang);
            args.extend(["--set".into(), format!("language-ietf={norm}")]);
            change_count += 1;
        }
        if let Some(def) = edit.set_default {
            args.extend(["--set".into(), format!("flag-default={}", bool_01(def))]);
            change_count += 1;
        }
        if let Some(forced) = edit.set_forced {
            args.extend(["--set".into(), format!("flag-forced={}", bool_01(forced))]);
            change_count += 1;
        }
        if let Some(v) = edit.set_flags.commentary {
            args.extend(["--set".into(), format!("flag-commentary={}", bool_01(v))]);
            change_count += 1;
        }
        if let Some(v) = edit.set_flags.hearing_impaired {
            args.extend([
                "--set".into(),
                format!("flag-hearing-impaired={}", bool_01(v)),
            ]);
            change_count += 1;
        }
        if let Some(v) = edit.set_flags.visual_impaired {
            args.extend(["--set".into(), format!("flag-visual-impaired={}", bool_01(v))]);
            change_count += 1;
        }
        if let Some(v) = edit.set_flags.text_descriptions {
            args.extend([
                "--set".into(),
                format!("flag-text-descriptions={}", bool_01(v)),
            ]);
            change_count += 1;
        }
        if let Some(v) = edit.set_flags.original {
            args.extend(["--set".into(), format!("flag-original={}", bool_01(v))]);
            change_count += 1;
        }
        if let Some(v) = edit.set_flags.enabled {
            args.extend(["--set".into(), format!("flag-enabled={}", bool_01(v))]);
            change_count += 1;
        }
    }

    if spec.delete_chapters {
        args.extend(["--chapters".into(), String::new()]);
        change_count += 1;
    } else if let Some(chap) = &spec.replace_chapters_file {
        args.extend(["--chapters".into(), chap.display().to_string()]);
        change_count += 1;
    }

    for &att_id in &spec.delete_attachment_ids {
        args.extend(["--delete-attachment".into(), att_id.to_string()]);
        change_count += 1;
    }

    for att in &spec.add_attachments {
        args.extend(["--attachment-name".into(), att.name.clone()]);
        if let Some(mime) = &att.mime_type {
            if !mime.trim().is_empty() {
                args.extend(["--attachment-mime-type".into(), mime.trim().to_string()]);
            }
        }
        args.extend(["--add-attachment".into(), att.file_path.display().to_string()]);
        change_count += 1;
    }

    if change_count == 0 {
        return Err(MkvPatchError::EmptyPatch);
    }

    Ok(args)
}

pub fn count_patch_changes(spec: &MkvHeaderPatchSpec) -> usize {
    let mut count = 0usize;
    if spec.clear_segment_title || spec.segment_title.is_some() {
        count += 1;
    }
    for edit in &spec.track_edits {
        if edit.clear_title || edit.set_title.is_some() {
            count += 1;
        }
        if edit.set_language_ietf.is_some() {
            count += 1;
        }
        if edit.set_default.is_some() {
            count += 1;
        }
        if edit.set_forced.is_some() {
            count += 1;
        }
        if edit.set_flags.commentary.is_some() {
            count += 1;
        }
        if edit.set_flags.hearing_impaired.is_some() {
            count += 1;
        }
        if edit.set_flags.visual_impaired.is_some() {
            count += 1;
        }
        if edit.set_flags.text_descriptions.is_some() {
            count += 1;
        }
        if edit.set_flags.original.is_some() {
            count += 1;
        }
        if edit.set_flags.enabled.is_some() {
            count += 1;
        }
    }
    if spec.delete_chapters || spec.replace_chapters_file.is_some() {
        count += 1;
    }
    count += spec.delete_attachment_ids.len();
    count += spec.add_attachments.len();
    count
}

fn snapshots_dir() -> PathBuf {
    nexusmuxer_win32::default_data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("header-snapshots")
}

fn is_mkv_or_webm(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "mkv" | "mka" | "mks" | "webm"))
}

fn compute_selector_map(tracks: &[nexusmuxer_protocol::Track]) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let mut v = 0usize;
    let mut a = 0usize;
    let mut s = 0usize;
    for t in tracks {
        match t.kind {
            TrackKind::Video => {
                v += 1;
                map.insert(t.index, format!("v{v}"));
            }
            TrackKind::Audio => {
                a += 1;
                map.insert(t.index, format!("a{a}"));
            }
            TrackKind::Subtitle => {
                s += 1;
                map.insert(t.index, format!("s{s}"));
            }
            _ => {}
        }
    }
    map
}

fn build_reverse_spec(snapshot: &HeaderPatchSnapshot) -> MkvHeaderPatchSpec {
    let (segment_title, clear_segment_title) = match &snapshot.original_title {
        Some(t) => (Some(t.clone()), false),
        None => (None, true),
    };
    let track_edits = snapshot
        .tracks
        .iter()
        .map(|st| MkvPatchTrackEdit {
            selector: st.selector.clone(),
            source_track_index: st.source_track_index,
            set_title: st.title.clone(),
            clear_title: st.title.is_none(),
            set_language_ietf: st.language.clone(),
            set_default: Some(st.is_default),
            set_forced: Some(st.is_forced),
            set_flags: TrackFlagsOverride {
                commentary: Some(st.flags.commentary),
                hearing_impaired: Some(st.flags.hearing_impaired),
                visual_impaired: Some(st.flags.visual_impaired),
                text_descriptions: Some(st.flags.text_descriptions),
                original: Some(st.flags.original),
                enabled: Some(st.flags.enabled),
            },
        })
        .collect();
    MkvHeaderPatchSpec {
        target_path: snapshot.target_path.clone(),
        segment_title,
        clear_segment_title,
        track_edits,
        replace_chapters_file: snapshot.original_chapters_xml.clone(),
        delete_chapters: snapshot.original_chapters_xml.is_none(),
        delete_attachment_ids: Vec::new(),
        add_attachments: Vec::new(),
        save_undo_snapshot: false,
    }
}

async fn run_mkvpropedit(bin: &Path, args: &[String]) -> Result<(), MkvPatchError> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = cmd.output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let msg = if !stdout.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        };
        return Err(MkvPatchError::ExecFailed(msg));
    }
    Ok(())
}

/// Executes an instant in-place EBML header patch via `mkvpropedit.exe`.
pub async fn patch_mkv_headers(
    spec: &MkvHeaderPatchSpec,
    tool_paths: &HashMap<ToolKind, PathBuf>,
    graph_cache: &MediaGraphCache,
) -> Result<MkvHeaderPatchResult, MkvPatchError> {
    let mkvpropedit_bin = tool_paths
        .get(&ToolKind::MkvPropEdit)
        .cloned()
        .ok_or(MkvPatchError::MissingTool)?;

    if !spec.target_path.is_file() {
        return Err(MkvPatchError::TargetNotFound(spec.target_path.clone()));
    }
    if !is_mkv_or_webm(&spec.target_path) {
        return Err(MkvPatchError::UnsupportedContainer);
    }

    let args = build_mkvpropedit_args(spec)?;
    let changes_applied = count_patch_changes(spec);
    let mut warnings = Vec::new();
    let mut undo_snapshot_id = None;

    if spec.save_undo_snapshot {
        let inspector = MediaInspector::new(tool_paths.clone());
        match inspector.inspect_cached(&spec.target_path, graph_cache).await {
            Ok(before_graph) => {
                if matches!(before_graph.container, ContainerFormat::Matroska | ContainerFormat::WebM) {
                    let snap_id = format!("snap_{}", uuid::Uuid::new_v4().simple());
                    let dir = snapshots_dir();
                    if std::fs::create_dir_all(&dir).is_ok() {
                        let selector_map = compute_selector_map(&before_graph.tracks);
                        let tracks: Vec<SnapshotTrackState> = spec
                            .track_edits
                            .iter()
                            .filter_map(|edit| {
                                let t = before_graph
                                    .tracks
                                    .iter()
                                    .find(|tr| tr.index == edit.source_track_index)?;
                                let sel = selector_map
                                    .get(&t.index)
                                    .cloned()
                                    .unwrap_or_else(|| edit.selector.clone());
                                Some(SnapshotTrackState {
                                    selector: sel,
                                    source_track_index: t.index,
                                    title: t.title.clone(),
                                    language: t.language.clone(),
                                    is_default: t.is_default,
                                    is_forced: t.is_forced,
                                    flags: t.flags,
                                })
                            })
                            .collect();

                        let mut original_chapters_xml = None;
                        if (spec.delete_chapters || spec.replace_chapters_file.is_some())
                            && !before_graph.chapters.is_empty()
                        {
                            if let Some(mkvextract_bin) = tool_paths.get(&ToolKind::MkvExtract) {
                                let ch_backup = dir.join(format!("{snap_id}_chapters.xml"));
                                let mut cmd = Command::new(mkvextract_bin);
                                cmd.args([
                                    "--ui-language",
                                    "en",
                                    &spec.target_path.display().to_string(),
                                    "chapters",
                                    &ch_backup.display().to_string(),
                                ]);
                                cmd.kill_on_drop(true);
                                #[cfg(windows)]
                                cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);
                                if let Ok(out) = cmd.output().await {
                                    if out.status.success() && ch_backup.is_file() {
                                        original_chapters_xml = Some(ch_backup);
                                    }
                                }
                            }
                        }

                        if !spec.delete_attachment_ids.is_empty() {
                            warnings.push(
                                "Deleted attachments cannot be restored from the lightweight header snapshot."
                                    .into(),
                            );
                        }

                        let snapshot = HeaderPatchSnapshot {
                            snapshot_id: snap_id.clone(),
                            target_path: spec.target_path.clone(),
                            original_title: before_graph.title.clone(),
                            tracks,
                            original_chapters_xml,
                        };
                        let snap_path = dir.join(format!("{snap_id}.json"));
                        let part_path = ScratchManager::part_path_preserving_ext(&snap_path);
                        if let Ok(json) = serde_json::to_string_pretty(&snapshot) {
                            if std::fs::write(&part_path, json).is_ok() {
                                let _ = std::fs::rename(&part_path, &snap_path);
                                undo_snapshot_id = Some(snap_id);
                            }
                        }
                    }
                }
            }
            Err(e) => warnings.push(format!("Skipped undo snapshot: {e}")),
        }
    }

    let started = Instant::now();
    run_mkvpropedit(&mkvpropedit_bin, &args).await?;
    let elapsed_ms = started.elapsed().as_millis() as u64;

    // Force fresh probe because in-place edits may keep file size identical.
    graph_cache.invalidate(&spec.target_path);
    let inspector = MediaInspector::new(tool_paths.clone());
    let updated_graph = inspector
        .inspect(&spec.target_path)
        .await
        .map_err(|e| MkvPatchError::Inspect(e.to_string()))?;

    let mut command_preview = Vec::with_capacity(args.len() + 1);
    command_preview.push("mkvpropedit".into());
    command_preview.extend(args);

    Ok(MkvHeaderPatchResult {
        target_path: spec.target_path.clone(),
        elapsed_ms,
        changes_applied,
        command_preview,
        undo_snapshot_id,
        updated_graph,
        warnings,
    })
}

/// Restores EBML headers from a previously saved lightweight snapshot.
pub async fn revert_mkv_header_patch(
    snapshot_id: &str,
    tool_paths: &HashMap<ToolKind, PathBuf>,
    graph_cache: &MediaGraphCache,
) -> Result<MkvHeaderPatchResult, MkvPatchError> {
    let snap_path = snapshots_dir().join(format!("{snapshot_id}.json"));
    if !snap_path.is_file() {
        return Err(MkvPatchError::SnapshotNotFound(snapshot_id.to_string()));
    }
    let raw = std::fs::read_to_string(&snap_path)?;
    let snapshot: HeaderPatchSnapshot = serde_json::from_str(&raw)?;
    let mut rev_spec = build_reverse_spec(&snapshot);
    // Do not wipe chapters on revert if original file had none and patch didn't touch chapters.
    if snapshot.original_chapters_xml.is_none() {
        rev_spec.delete_chapters = false;
    }
    let res = patch_mkv_headers(&rev_spec, tool_paths, graph_cache).await?;
    if let Some(ch_path) = snapshot.original_chapters_xml {
        let _ = std::fs::remove_file(ch_path);
    }
    let _ = std::fs::remove_file(&snap_path);
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexusmuxer_protocol::{MkvPatchAttachmentAdd, TrackFlagsRfc9559};

    #[test]
    fn builds_complete_mkvpropedit_command_args() {
        let spec = MkvHeaderPatchSpec {
            target_path: PathBuf::from(r"D:\Movies\remux.mkv"),
            segment_title: Some("Film 4K".into()),
            clear_segment_title: false,
            track_edits: vec![
                MkvPatchTrackEdit {
                    selector: "a1".into(),
                    source_track_index: 1,
                    set_title: Some("Italiano · TrueHD 7.1 Atmos".into()),
                    clear_title: false,
                    set_language_ietf: Some("it_it".into()),
                    set_default: Some(true),
                    set_forced: Some(false),
                    set_flags: TrackFlagsOverride {
                        commentary: Some(false),
                        original: Some(true),
                        ..Default::default()
                    },
                },
                MkvPatchTrackEdit {
                    selector: "s2".into(),
                    source_track_index: 3,
                    set_title: None,
                    clear_title: true,
                    set_language_ietf: Some("es-419".into()),
                    set_default: None,
                    set_forced: Some(true),
                    set_flags: TrackFlagsOverride {
                        hearing_impaired: Some(true),
                        ..Default::default()
                    },
                },
            ],
            replace_chapters_file: Some(PathBuf::from(r"D:\Movies\ch.xml")),
            delete_chapters: false,
            delete_attachment_ids: vec![2],
            add_attachments: vec![MkvPatchAttachmentAdd {
                file_path: PathBuf::from(r"D:\Movies\cover.jpg"),
                name: "cover.jpg".into(),
                mime_type: Some("image/jpeg".into()),
            }],
            save_undo_snapshot: true,
        };

        let args = build_mkvpropedit_args(&spec).expect("valid args");
        assert!(args.windows(2).any(|w| w == ["--edit", "info"]));
        assert!(args.windows(2).any(|w| w == ["--set", "title=Film 4K"]));
        assert!(args.windows(2).any(|w| w == ["--edit", "track:a1"]));
        assert!(args.windows(2).any(|w| w == ["--set", "language-ietf=it-IT"]));
        assert!(args.windows(2).any(|w| w == ["--set", "flag-default=1"]));
        assert!(args.windows(2).any(|w| w == ["--set", "flag-original=1"]));
        assert!(args.windows(2).any(|w| w == ["--edit", "track:s2"]));
        assert!(args.windows(2).any(|w| w == ["--delete", "name"]));
        assert!(args.windows(2).any(|w| w == ["--set", "language-ietf=es-419"]));
        assert!(args.windows(2).any(|w| w == ["--set", "flag-forced=1"]));
        assert!(args.windows(2).any(|w| w == ["--set", "flag-hearing-impaired=1"]));
        assert!(args.windows(2).any(|w| w == ["--chapters", r"D:\Movies\ch.xml"]));
        assert!(args.windows(2).any(|w| w == ["--delete-attachment", "2"]));
        assert!(args.windows(2).any(|w| w == ["--add-attachment", r"D:\Movies\cover.jpg"]));
    }

    #[test]
    fn reverse_spec_restores_original_flags_and_title() {
        let snap = HeaderPatchSnapshot {
            snapshot_id: "s1".into(),
            target_path: PathBuf::from(r"D:\Movies\remux.mkv"),
            original_title: None,
            tracks: vec![SnapshotTrackState {
                selector: "a1".into(),
                source_track_index: 1,
                title: Some("Original".into()),
                language: Some("eng".into()),
                is_default: true,
                is_forced: false,
                flags: TrackFlagsRfc9559 {
                    commentary: true,
                    hearing_impaired: false,
                    visual_impaired: false,
                    text_descriptions: false,
                    original: true,
                    enabled: true,
                },
            }],
            original_chapters_xml: None,
        };
        let rev = build_reverse_spec(&snap);
        assert!(rev.clear_segment_title);
        assert_eq!(rev.track_edits[0].set_title.as_deref(), Some("Original"));
        assert_eq!(rev.track_edits[0].set_flags.commentary, Some(true));
        assert_eq!(rev.track_edits[0].set_flags.original, Some(true));
    }
}
