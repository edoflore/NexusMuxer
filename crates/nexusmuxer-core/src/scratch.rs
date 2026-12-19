use nexusmuxer_protocol::{CleanupPolicy, SCRATCH_JOB_PREFIX};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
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
            tokio::fs::remove_dir_all(&self.workspace_dir).await?;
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
}
