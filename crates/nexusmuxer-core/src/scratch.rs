use nexusmuxer_protocol::{CleanupPolicy, JobOutputMode, JobSpec, SCRATCH_JOB_PREFIX};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{info, warn};

const MANIFEST_FILENAME: &str = "manifest.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceManifest {
    pub job_id: String,
    pub completed_nodes: HashMap<String, CompletedNodeRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletedNodeRecord {
    pub fingerprint: String,
    pub outputs: Vec<PathBuf>,
}

/// Manages the `nexmux_job_<id>` temporary directory, atomic writes
/// (`.part.<ext>`), and on-disk checkpoints for DAG node resumption.
pub struct ScratchManager {
    job_id: String,
    workspace_dir: PathBuf,
    manifest: WorkspaceManifest,
}

impl ScratchManager {
    pub fn new(scratch_root: &Path, job_id: impl Into<String>) -> Self {
        let job_id = job_id.into();
        let workspace_dir = scratch_root.join(format!("{SCRATCH_JOB_PREFIX}{job_id}"));
        let manifest = WorkspaceManifest {
            job_id: job_id.clone(),
            completed_nodes: HashMap::new(),
        };
        Self {
            job_id,
            workspace_dir,
            manifest,
        }
    }

    /// Generates a short, unique ID for a new job (12 hex characters).
    pub fn generate_job_id() -> String {
        let raw = uuid::Uuid::new_v4().simple().to_string();
        raw[..12].to_string()
    }

    pub fn workspace_dir(&self) -> &Path {
        &self.workspace_dir
    }

    pub fn job_id(&self) -> &str {
        &self.job_id
    }

    /// Creates the working directory (if missing) and loads any existing `manifest.json`
    /// to reuse nodes already completed in a previous run.
    pub async fn init(&mut self) -> io::Result<()> {
        tokio::fs::create_dir_all(&self.workspace_dir).await?;
        let manifest_path = self.manifest_path();
        if manifest_path.is_file() {
            match tokio::fs::read_to_string(&manifest_path).await {
                Ok(raw) => match serde_json::from_str::<WorkspaceManifest>(&raw) {
                    Ok(loaded) if loaded.job_id == self.job_id => {
                        info!(
                            "Loaded previous checkpoint ({} completed nodes) from {}",
                            loaded.completed_nodes.len(),
                            manifest_path.display()
                        );
                        self.manifest = loaded;
                    }
                    Ok(_) => {
                        warn!("Ignoring manifest: mismatched job_id");
                    }
                    Err(e) => {
                        warn!("Manifest corrupted or unreadable ({e}), starting from scratch");
                    }
                },
                Err(e) => {
                    warn!("Failed to read existing manifest: {e}");
                }
            }
        }
        Ok(())
    }

    /// Builds a temporary `.part` path while preserving the original extension
    /// (e.g. `movie.mkv` -> `movie.part.mkv`) so tools always recognize the container format.
    pub fn part_path_preserving_ext(final_path: &Path) -> PathBuf {
        let stem = final_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("output");
        let name = match final_path.extension().and_then(|e| e.to_str()) {
            Some(ext) if !ext.is_empty() => format!("{stem}.part.{ext}"),
            _ => format!("{stem}.part"),
        };
        match final_path.parent() {
            Some(parent) => parent.join(name),
            None => PathBuf::from(name),
        }
    }

    /// Atomically moves a `.part` file to its final path.
    pub async fn commit_atomic(part_path: &Path, final_path: &Path) -> io::Result<()> {
        if let Some(parent) = final_path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }
        if final_path.exists() {
            let _ = tokio::fs::remove_file(final_path).await;
        }
        tokio::fs::rename(part_path, final_path).await
    }

    /// Checks whether a node was already completed with the same configuration
    /// and all of its output files exist intact (non-empty) on disk.
    pub fn is_node_cached(
        &self,
        node_id: &str,
        fingerprint: &str,
        expected_outputs: &[PathBuf],
    ) -> bool {
        let Some(rec) = self.manifest.completed_nodes.get(node_id) else {
            return false;
        };
        if rec.fingerprint != fingerprint {
            return false;
        }
        if expected_outputs.is_empty() {
            return false;
        }
        expected_outputs.iter().all(|p| {
            std::fs::metadata(p)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
        })
    }

    /// Records node completion and atomically saves `manifest.json`.
    pub async fn mark_node_completed(
        &mut self,
        node_id: String,
        fingerprint: String,
        outputs: Vec<PathBuf>,
    ) -> io::Result<()> {
        self.manifest.completed_nodes.insert(
            node_id,
            CompletedNodeRecord {
                fingerprint,
                outputs,
            },
        );
        self.save_manifest().await
    }

    /// Applies the cleanup policy at the end of the job.
    pub async fn apply_cleanup(&self, policy: CleanupPolicy, succeeded: bool) -> io::Result<()> {
        let should_delete = match policy {
            CleanupPolicy::AlwaysDelete => true,
            CleanupPolicy::KeepAllIntermediates => false,
            CleanupPolicy::DeleteOnSuccessKeepOnError => succeeded,
        };

        if should_delete && self.workspace_dir.exists() {
            info!("Cleaning up scratch workspace: {}", self.workspace_dir.display());
            remove_dir_all_with_retry(&self.workspace_dir).await?;
        }
        Ok(())
    }

    fn manifest_path(&self) -> PathBuf {
        self.workspace_dir.join(MANIFEST_FILENAME)
    }

    async fn save_manifest(&self) -> io::Result<()> {
        let target = self.manifest_path();
        let tmp = self.workspace_dir.join("manifest.part.json");
        let data = serde_json::to_string_pretty(&self.manifest)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        tokio::fs::write(&tmp, data).await?;
        Self::commit_atomic(&tmp, &target).await
    }
}

/// Returns the directory containing the job's final output (used as the scratch root
/// when the user disables automatic temp cleanup so incomplete files live beside the output).
pub fn resolve_output_parent_dir(output: &JobOutputMode) -> Option<PathBuf> {
    match output {
        JobOutputMode::Mux { output_path, .. } => output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf),
        JobOutputMode::Bluray { output_path, .. } => output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf),
        JobOutputMode::Demux { output_dir, .. } => {
            (!output_dir.as_os_str().is_empty()).then(|| output_dir.clone())
        }
        JobOutputMode::PatchMkvInPlace { target_path, .. } => target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf),
    }
}

/// Resolves the effective scratch root for a job:
/// - Explicit `spec.scratch_dir` always wins.
/// - Otherwise, when `cleanup_policy != AlwaysDelete`, temporary files are placed in the
///   final output directory so incomplete files remain accessible to the user.
/// - Otherwise (`AlwaysDelete`), `default_scratch_root` is used (and wiped unconditionally on exit).
pub fn resolve_effective_scratch_root(spec: &JobSpec, default_scratch_root: &Path) -> PathBuf {
    if let Some(dir) = spec
        .scratch_dir
        .as_ref()
        .filter(|d| !d.as_os_str().is_empty())
    {
        return dir.clone();
    }
    if spec.cleanup_policy != CleanupPolicy::AlwaysDelete {
        if let Some(out_dir) = resolve_output_parent_dir(&spec.output) {
            return out_dir;
        }
    }
    default_scratch_root.to_path_buf()
}

fn is_retryable_cleanup_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5) | Some(32))
}

/// Removes a file with short progressive retries to handle brief Windows sharing violations
/// immediately after a child process bound to the Win32 Job Object is terminated.
pub async fn remove_file_with_retry(path: &Path) -> io::Result<()> {
    let delays_ms: [u64; 15] = [
        30, 30, 50, 50, 100, 100, 100, 150, 150, 200, 200, 200, 200, 200, 200,
    ];
    let mut attempt = 0usize;
    loop {
        match tokio::fs::remove_file(path).await {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if is_retryable_cleanup_error(&e) && attempt < delays_ms.len() => {
                tokio::time::sleep(Duration::from_millis(delays_ms[attempt])).await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Recursively removes a directory with short progressive retries to handle brief Windows
/// sharing violations after child process termination.
pub async fn remove_dir_all_with_retry(path: &Path) -> io::Result<()> {
    let delays_ms: [u64; 15] = [
        30, 30, 50, 50, 100, 100, 100, 150, 150, 200, 200, 200, 200, 200, 200,
    ];
    let mut attempt = 0usize;
    loop {
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if is_retryable_cleanup_error(&e) && attempt < delays_ms.len() => {
                tokio::time::sleep(Duration::from_millis(delays_ms[attempt])).await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Normalizes a filesystem path into a case-insensitive key for collision detection
/// across Windows paths with mixed slashes or trailing separators.
pub fn normalize_path_key(path: &Path) -> String {
    let mut s = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// Splits a trailing numeric collision suffix `_N` (`N >= 2`, no leading zeros).
fn split_trailing_collision_suffix(stem: &str) -> Option<(&str, u32)> {
    let (prefix, suffix) = stem.rsplit_once('_')?;
    if prefix.is_empty()
        || suffix.is_empty()
        || suffix.starts_with('0')
        || !suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let num = suffix.parse::<u32>().ok()?;
    if num < 2 {
        return None;
    }
    Some((prefix, num))
}

fn format_file_candidate(parent: Option<&Path>, stem: &str, ext: Option<&str>) -> PathBuf {
    let name = match ext {
        Some(e) if !e.is_empty() => format!("{stem}.{e}"),
        _ => stem.to_string(),
    };
    match parent {
        Some(p) if !p.as_os_str().is_empty() => p.join(name),
        _ => PathBuf::from(name),
    }
}

fn is_file_path_occupied(candidate: &Path, reserved: &HashSet<String>) -> bool {
    if reserved.contains(&normalize_path_key(candidate)) {
        return true;
    }
    if std::fs::symlink_metadata(candidate).is_ok() {
        return true;
    }
    let part = ScratchManager::part_path_preserving_ext(candidate);
    std::fs::symlink_metadata(part).is_ok()
}

/// Resolves a candidate output file path so it never collides with existing files,
/// in-progress `.part` files, or paths reserved in `reserved` (normalized via [`normalize_path_key`]).
/// Appends `_2`, `_3`, ... on collision; increments an existing suffix when the prefix ends with
/// `_muxed` or when the base path without the suffix is also occupied.
pub fn resolve_unique_file_path(desired: &Path, reserved: &HashSet<String>) -> PathBuf {
    if desired.as_os_str().is_empty() || desired.file_name().is_none() {
        return desired.to_path_buf();
    }
    if !is_file_path_occupied(desired, reserved) {
        return desired.to_path_buf();
    }

    let parent = desired.parent();
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = desired.extension().and_then(|e| e.to_str());

    let (base_stem, start_idx) = if let Some((prefix, n)) = split_trailing_collision_suffix(stem) {
        let prefix_is_muxed = prefix.to_ascii_lowercase().ends_with("_muxed");
        let base_candidate = format_file_candidate(parent, prefix, ext);
        if prefix_is_muxed || is_file_path_occupied(&base_candidate, reserved) {
            (prefix, n.saturating_add(1))
        } else {
            (stem, 2)
        }
    } else {
        (stem, 2)
    };

    for idx in start_idx..=u32::MAX {
        let candidate = format_file_candidate(parent, &format!("{base_stem}_{idx}"), ext);
        if !is_file_path_occupied(&candidate, reserved) {
            return candidate;
        }
    }

    desired.to_path_buf()
}

fn is_dir_path_occupied(candidate: &Path, reserved: &HashSet<String>) -> bool {
    if reserved.contains(&normalize_path_key(candidate)) {
        return true;
    }
    if std::fs::symlink_metadata(candidate).is_ok() {
        if !candidate.is_dir() {
            return true;
        }
        return std::fs::read_dir(candidate)
            .map(|mut it| it.next().is_some())
            .unwrap_or(true);
    }
    false
}

/// Resolves a candidate output directory path without splitting on dots (e.g. `Movie.2024.4K`).
/// Existing empty directories are reused; files, non-empty directories, or reserved paths get
/// `_2`, `_3`, ... appended.
pub fn resolve_unique_dir_path(desired: &Path, reserved: &HashSet<String>) -> PathBuf {
    if desired.as_os_str().is_empty() {
        return desired.to_path_buf();
    }
    let Some(name_os) = desired.file_name() else {
        return desired.to_path_buf();
    };
    if !is_dir_path_occupied(desired, reserved) {
        return desired.to_path_buf();
    }

    let parent = desired.parent();
    let name = name_os.to_string_lossy();
    let join_name = |s: &str| -> PathBuf {
        match parent {
            Some(p) if !p.as_os_str().is_empty() => p.join(s),
            _ => PathBuf::from(s),
        }
    };

    let (base_name, start_idx) = if let Some((prefix, n)) = split_trailing_collision_suffix(&name) {
        let base_candidate = join_name(prefix);
        if is_dir_path_occupied(&base_candidate, reserved) {
            (prefix.to_string(), n.saturating_add(1))
        } else {
            (name.into_owned(), 2)
        }
    } else {
        (name.into_owned(), 2)
    };

    for idx in start_idx..=u32::MAX {
        let candidate = join_name(&format!("{base_name}_{idx}"));
        if !is_dir_path_occupied(&candidate, reserved) {
            return candidate;
        }
    }

    desired.to_path_buf()
}

/// Resolves a job's primary output path against disk entries and `reserved` active paths.
/// Returns `Some((original_path, resolved_path))` when the path was renamed.
/// `JobOutputMode::Demux` is skipped here because individual stream collisions are handled in `JobPlanner`.
pub fn resolve_unique_job_output(
    output: &mut JobOutputMode,
    reserved: &HashSet<String>,
) -> Option<(PathBuf, PathBuf)> {
    match output {
        JobOutputMode::Mux { output_path, .. } => {
            let resolved = resolve_unique_file_path(output_path, reserved);
            if resolved != *output_path {
                let original = std::mem::replace(output_path, resolved.clone());
                Some((original, resolved))
            } else {
                None
            }
        }
        JobOutputMode::Bluray {
            output_path,
            as_iso,
        } => {
            let resolved = if *as_iso {
                resolve_unique_file_path(output_path, reserved)
            } else {
                resolve_unique_dir_path(output_path, reserved)
            };
            if resolved != *output_path {
                let original = std::mem::replace(output_path, resolved.clone());
                Some((original, resolved))
            } else {
                None
            }
        }
        JobOutputMode::Demux { .. } | JobOutputMode::PatchMkvInPlace { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_path_preserves_extension() {
        let p = Path::new("movie.mkv");
        assert_eq!(
            ScratchManager::part_path_preserving_ext(p),
            PathBuf::from("movie.part.mkv")
        );

        let no_ext = Path::new("stream");
        assert_eq!(
            ScratchManager::part_path_preserving_ext(no_ext),
            PathBuf::from("stream.part")
        );
    }

    #[tokio::test]
    async fn scratch_checkpoint_persists_and_reloads() {
        let root = std::env::temp_dir();
        let job_id = format!("ut_{}", ScratchManager::generate_job_id());

        let mut sm = ScratchManager::new(&root, &job_id);
        sm.init().await.unwrap();

        let artifact = sm.workspace_dir().join("track0.hevc");
        let part = ScratchManager::part_path_preserving_ext(&artifact);
        tokio::fs::write(&part, b"hevc-data").await.unwrap();
        ScratchManager::commit_atomic(&part, &artifact).await.unwrap();

        sm.mark_node_completed("n1".into(), "fp1".into(), vec![artifact.clone()])
            .await
            .unwrap();

        // Reload in a new instance to simulate resumption
        let mut sm2 = ScratchManager::new(&root, &job_id);
        sm2.init().await.unwrap();
        assert!(sm2.is_node_cached("n1", "fp1", std::slice::from_ref(&artifact)));
        assert!(!sm2.is_node_cached("n1", "fp_changed", std::slice::from_ref(&artifact)));

        sm2.apply_cleanup(CleanupPolicy::AlwaysDelete, true)
            .await
            .unwrap();
        assert!(!sm2.workspace_dir().exists());
    }

    #[test]
    fn resolves_unique_file_and_dir_paths_with_suffixes() {
        let root = std::env::temp_dir().join(format!(
            "nexmux_collision_ut_{}",
            ScratchManager::generate_job_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let empty_res = HashSet::new();

        // Non-existing file stays unchanged
        let base = root.join("movie_muxed.mkv");
        assert_eq!(resolve_unique_file_path(&base, &empty_res), base);

        // Existing movie_muxed.mkv -> movie_muxed_2.mkv
        std::fs::write(&base, b"a").unwrap();
        let suff2 = root.join("movie_muxed_2.mkv");
        assert_eq!(resolve_unique_file_path(&base, &empty_res), suff2);

        // Existing movie_muxed.mkv + movie_muxed_2.mkv -> movie_muxed_3.mkv
        std::fs::write(&suff2, b"b").unwrap();
        let suff3 = root.join("movie_muxed_3.mkv");
        assert_eq!(resolve_unique_file_path(&base, &empty_res), suff3);

        // Re-submitting movie_muxed_2.mkv -> movie_muxed_3.mkv even if base was deleted
        std::fs::remove_file(&base).unwrap();
        assert_eq!(resolve_unique_file_path(&suff2, &empty_res), suff3);

        // Standalone sequel title Terminator_2.mkv -> Terminator_2_2.mkv -> Terminator_2_3.mkv
        let seq = root.join("Terminator_2.mkv");
        std::fs::write(&seq, b"t").unwrap();
        let seq2 = root.join("Terminator_2_2.mkv");
        assert_eq!(resolve_unique_file_path(&seq, &empty_res), seq2);
        std::fs::write(&seq2, b"t2").unwrap();
        let seq3 = root.join("Terminator_2_3.mkv");
        assert_eq!(resolve_unique_file_path(&seq2, &empty_res), seq3);

        // Zero-padded Episode_02.mkv -> Episode_02_2.mkv
        let ep = root.join("Episode_02.mkv");
        std::fs::write(&ep, b"e").unwrap();
        assert_eq!(
            resolve_unique_file_path(&ep, &empty_res),
            root.join("Episode_02_2.mkv")
        );

        // Existing .part.mkv triggers _2 suffix
        let part_base = root.join("clip_muxed.mkv");
        std::fs::write(ScratchManager::part_path_preserving_ext(&part_base), b"p").unwrap();
        assert_eq!(
            resolve_unique_file_path(&part_base, &empty_res),
            root.join("clip_muxed_2.mkv")
        );

        // Case-insensitive collision via reserved set
        let reserved_target = root.join("Upper_Muxed.mkv");
        let mut reserved = HashSet::new();
        reserved.insert(normalize_path_key(&root.join("upper_muxed.mkv")));
        assert_eq!(
            resolve_unique_file_path(&reserved_target, &reserved),
            root.join("Upper_Muxed_2.mkv")
        );

        // Directory: empty directory is reused, non-empty dotted directory gets _2
        let dir = root.join("Movie.2024.4K");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(resolve_unique_dir_path(&dir, &empty_res), dir);
        std::fs::write(dir.join("index.bdmv"), b"bd").unwrap();
        assert_eq!(
            resolve_unique_dir_path(&dir, &empty_res),
            root.join("Movie.2024.4K_2")
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
