use nexusmuxer_protocol::{ToolBinaryInfo, ToolKind, ToolSource, ToolchainStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use tokio::process::Command;

const TOOLCHAIN_CACHE_FILENAME: &str = "toolchain_cache.json";
const TOOLCHAIN_CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ToolchainVersionCacheFile {
    version: u32,
    entries: HashMap<String, CachedToolVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedToolVersion {
    path: String,
    file_size: u64,
    modified_unix_secs: u64,
    version: String,
}

fn default_toolchain_cache_path() -> Option<PathBuf> {
    nexusmuxer_win32::default_data_dir().map(|d| d.join(TOOLCHAIN_CACHE_FILENAME))
}

fn tool_file_signature(bin_path: &Path) -> Option<(String, u64, u64)> {
    let meta = std::fs::metadata(bin_path).ok()?;
    let modified_unix_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some((
        bin_path.to_string_lossy().to_ascii_lowercase(),
        meta.len(),
        modified_unix_secs,
    ))
}

fn load_toolchain_cache(cache_path: Option<&Path>) -> ToolchainVersionCacheFile {
    let Some(path) = cache_path else {
        return ToolchainVersionCacheFile {
            version: TOOLCHAIN_CACHE_VERSION,
            entries: HashMap::new(),
        };
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return ToolchainVersionCacheFile {
            version: TOOLCHAIN_CACHE_VERSION,
            entries: HashMap::new(),
        };
    };
    match serde_json::from_str::<ToolchainVersionCacheFile>(&raw) {
        Ok(parsed) if parsed.version == TOOLCHAIN_CACHE_VERSION => parsed,
        _ => ToolchainVersionCacheFile {
            version: TOOLCHAIN_CACHE_VERSION,
            entries: HashMap::new(),
        },
    }
}

fn save_toolchain_cache(cache_path: &Path, cache: &ToolchainVersionCacheFile) {
    if let Some(parent) = cache_path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let Ok(json) = serde_json::to_string_pretty(cache) else {
        return;
    };
    let part = cache_path.with_file_name("toolchain_cache.part.json");
    if std::fs::write(&part, json).is_ok() {
        if cache_path.exists() {
            let _ = std::fs::remove_file(cache_path);
        }
        let _ = std::fs::rename(&part, cache_path);
    }
}

#[derive(Debug, Clone)]
pub struct ToolchainConfig {
    /// Dedicated portable tools directory (e.g. `<exe_dir>\tools` or `<install_dir>\tools`).
    pub portable_tools_dir: Option<PathBuf>,
    /// Explicit per-binary path overrides (from user settings).
    pub overrides: HashMap<ToolKind, PathBuf>,
    /// If true, searches Windows PATH when a tool is not present locally.
    pub allow_system_path: bool,
}

impl Default for ToolchainConfig {
    fn default() -> Self {
        let portable_tools_dir = detect_portable_tools_dir();

        Self {
            portable_tools_dir,
            overrides: HashMap::new(),
            allow_system_path: true,
        }
    }
}

/// Detects the `tools` directory next to the executable (`<exe_dir>\tools`),
/// one level up (`<install_dir>\tools` when the executable is in `<install_dir>\bin`),
/// or two levels up in development layout (`target\{debug|release}\nexusmuxer.exe` -> `<repo>\tools`).
fn detect_portable_tools_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;

    let direct = exe_dir.join("tools");
    if direct.is_dir() {
        return Some(direct);
    }

    if let Some(parent_dir) = exe_dir.parent() {
        let sibling = parent_dir.join("tools");
        if sibling.is_dir() {
            return Some(sibling);
        }
        if let Some(grand_parent) = parent_dir.parent() {
            let repo_tools = grand_parent.join("tools");
            if repo_tools.is_dir() {
                return Some(repo_tools);
            }
        }
    }

    Some(direct)
}

pub struct ToolchainManager {
    config: ToolchainConfig,
}

impl ToolchainManager {
    pub fn new(config: ToolchainConfig) -> Self {
        Self { config }
    }

    /// Scans all supported tools in parallel and queries their versions,
    /// reusing cached version strings when each binary's `(path, size, mtime)` is unchanged.
    pub async fn inspect(&self) -> ToolchainStatus {
        let cache_path = default_toolchain_cache_path();
        self.inspect_with_cache_path(cache_path.as_deref()).await
    }

    pub async fn inspect_with_cache_path(&self, cache_path: Option<&Path>) -> ToolchainStatus {
        let mut search_dirs = Vec::new();
        if let Some(dir) = &self.config.portable_tools_dir {
            search_dirs.push(dir.clone());
        }
        for local in nexusmuxer_win32::default_install_dirs() {
            let local_tools = local.join("tools");
            if !search_dirs.contains(&local_tools) {
                search_dirs.push(local_tools);
            }
        }

        let cached = load_toolchain_cache(cache_path);
        let mut handles = Vec::with_capacity(ToolKind::ALL.len());
        for &kind in ToolKind::ALL {
            let cfg = self.config.clone();
            let cache_key = format!("{kind:?}");
            let cached_entry = cached.entries.get(&cache_key).cloned();
            handles.push(tokio::spawn(async move {
                let (info, new_entry) = detect_tool(kind, &cfg, cached_entry.as_ref()).await;
                (cache_key, info, new_entry)
            }));
        }

        let mut tools = Vec::with_capacity(handles.len());
        let mut next_entries = cached.entries.clone();
        let mut dirty = false;
        for handle in handles {
            if let Ok((cache_key, info, new_entry)) = handle.await {
                if let Some(entry) = new_entry {
                    next_entries.insert(cache_key, entry);
                    dirty = true;
                }
                tools.push(info);
            }
        }

        if dirty {
            if let Some(path) = cache_path {
                save_toolchain_cache(
                    path,
                    &ToolchainVersionCacheFile {
                        version: TOOLCHAIN_CACHE_VERSION,
                        entries: next_entries,
                    },
                );
            }
        }

        let core_ready = tools
            .iter()
            .filter(|t| t.required_core)
            .all(|t| t.available);

        ToolchainStatus {
            core_ready,
            search_dirs,
            tools,
        }
    }

    /// Quickly resolves available binary paths without invoking `--version`.
    pub fn resolve_paths(&self) -> HashMap<ToolKind, PathBuf> {
        let mut map = HashMap::new();
        for &kind in ToolKind::ALL {
            let (_, path) = resolve_binary_path(kind, &self.config);
            if let Some(p) = path {
                map.insert(kind, p);
            }
        }
        map
    }
}

async fn detect_tool(
    kind: ToolKind,
    config: &ToolchainConfig,
    cached: Option<&CachedToolVersion>,
) -> (ToolBinaryInfo, Option<CachedToolVersion>) {
    let filename = kind.windows_filename().to_string();
    let required_core = kind.is_required_core();

    let (source, path) = resolve_binary_path(kind, config);

    let Some(bin_path) = path else {
        return (
            ToolBinaryInfo {
                kind,
                filename,
                required_core,
                available: false,
                source: ToolSource::Missing,
                path: None,
                version: None,
                error: None,
            },
            None,
        );
    };

    if kind.skip_version_spawn() {
        let version_label = if kind.is_library() {
            "DLL present (version detected on load)".to_string()
        } else {
            "Present".to_string()
        };
        return (
            ToolBinaryInfo {
                kind,
                filename,
                required_core,
                available: true,
                source,
                path: Some(bin_path),
                version: Some(version_label),
                error: None,
            },
            None,
        );
    }

    let sig = tool_file_signature(&bin_path);
    if let (Some(entry), Some((sig_path, sig_size, sig_mtime))) = (cached, sig.as_ref()) {
        if entry.path == *sig_path
            && entry.file_size == *sig_size
            && entry.modified_unix_secs == *sig_mtime
        {
            return (
                ToolBinaryInfo {
                    kind,
                    filename,
                    required_core,
                    available: true,
                    source,
                    path: Some(bin_path),
                    version: Some(entry.version.clone()),
                    error: None,
                },
                None,
            );
        }
    }

    match query_tool_version(kind, &bin_path).await {
        Ok(version) => {
            let new_entry = sig.map(|(sig_path, sig_size, sig_mtime)| CachedToolVersion {
                path: sig_path,
                file_size: sig_size,
                modified_unix_secs: sig_mtime,
                version: version.clone(),
            });
            (
                ToolBinaryInfo {
                    kind,
                    filename,
                    required_core,
                    available: true,
                    source,
                    path: Some(bin_path),
                    version: Some(version),
                    error: None,
                },
                new_entry,
            )
        }
        Err(err) => (
            ToolBinaryInfo {
                kind,
                filename,
                required_core,
                available: false,
                source,
                path: Some(bin_path),
                version: None,
                error: Some(err),
            },
            None,
        ),
    }
}

fn resolve_binary_path(kind: ToolKind, config: &ToolchainConfig) -> (ToolSource, Option<PathBuf>) {
    let filename = kind.windows_filename();

    if let Some(custom) = config.overrides.get(&kind) {
        if custom.is_file() {
            return (ToolSource::Override, Some(custom.clone()));
        }
    }

    if let Some(portable_dir) = &config.portable_tools_dir {
        if let Some(found) = check_tool_dir(portable_dir, kind, filename) {
            return (ToolSource::PortableDir, Some(found));
        }
        // Supports installer layout `{app}\bin\nexusmuxer.exe` + `{app}\tools\`
        if let Some(parent_tools) = portable_dir
            .parent()
            .and_then(|p| p.parent())
            .map(|root| root.join("tools"))
        {
            if let Some(found) = check_tool_dir(&parent_tools, kind, filename) {
                return (ToolSource::PortableDir, Some(found));
            }
        }
    }

    for local_dir in nexusmuxer_win32::default_install_dirs() {
        let local_tools = local_dir.join("tools");
        if let Some(found) = check_tool_dir(&local_tools, kind, filename) {
            return (ToolSource::LocalAppData, Some(found));
        }
    }

    if let Some(found) = find_in_well_known_windows_dirs(kind, filename) {
        return (ToolSource::PortableDir, Some(found));
    }

    if config.allow_system_path {
        if let Some(found) = find_in_system_path(filename) {
            return (ToolSource::SystemPath, Some(found));
        }
    }

    (ToolSource::Missing, None)
}

fn check_tool_dir(base_dir: &Path, kind: ToolKind, filename: &str) -> Option<PathBuf> {
    let direct = base_dir.join(filename);
    if direct.is_file() {
        return Some(direct);
    }
    if let Some(subdir) = kind.isolated_subdir() {
        let nested = base_dir.join(subdir).join(filename);
        if nested.is_file() {
            return Some(nested);
        }
    }
    None
}

fn find_in_well_known_windows_dirs(kind: ToolKind, filename: &str) -> Option<PathBuf> {
    let mut dirs = Vec::new();

    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let pf = PathBuf::from(pf);
        dirs.push(pf.join("MKVToolNix"));
        dirs.push(pf.join("GPAC"));
        dirs.push(pf.join("MediaInfo"));
        dirs.push(pf.join("FFmpeg").join("bin"));
        dirs.push(pf.join("Subtitle Edit"));
    }

    for dir in dirs {
        if let Some(found) = check_tool_dir(&dir, kind, filename) {
            return Some(found);
        }
    }
    None
}

fn find_in_system_path(filename: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(filename);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Resolves the `tools/` root directory from any tool binary located directly in `tools/`
/// or in an isolated subdirectory (e.g. `tools\subtitleedit\seconv.exe` or
/// `tools\vs\Lib\site-packages\vapoursynth\vspipe.exe`).
pub fn resolve_tools_root_from_tool(tool_path: &Path) -> Option<PathBuf> {
    let mut cur = tool_path.parent();
    while let Some(dir) = cur {
        if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
            if name.eq_ignore_ascii_case("tools") {
                return Some(dir.to_path_buf());
            }
        }
        cur = dir.parent();
    }
    tool_path
        .parent()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
}

/// Resolves the `tools/` root directory from the resolved `tool_paths` map.
pub fn resolve_tools_root(tools: &HashMap<ToolKind, PathBuf>) -> Option<PathBuf> {
    for kind in [
        ToolKind::VsPipe,
        ToolKind::SubtitleEdit,
        ToolKind::Tesseract,
        ToolKind::Ffmpeg,
        ToolKind::MkvMerge,
    ] {
        if let Some(path) = tools.get(&kind) {
            if let Some(root) = resolve_tools_root_from_tool(path) {
                if root.is_dir() {
                    return Some(root);
                }
            }
        }
    }
    ToolchainConfig::default().portable_tools_dir
}

/// Locates the bundled embedded Python interpreter (`tools\vs\python.exe`) and
/// unified local OCR runner script (`tools\ocr\nexmux_ocr.py`).
pub fn resolve_ocr_python_and_script(
    tools: &HashMap<ToolKind, PathBuf>,
) -> Option<(PathBuf, PathBuf)> {
    let root = resolve_tools_root(tools)?;
    let python = root.join("vs").join("python.exe");
    let script = root.join("ocr").join("nexmux_ocr.py");
    if python.is_file() && script.is_file() {
        Some((python, script))
    } else {
        None
    }
}

/// Locates the bundled PP-OCRv5 Mobile ONNX models directory (`tools\ocr\models`).
pub fn resolve_paddle_models_dir(tools: &HashMap<ToolKind, PathBuf>) -> Option<PathBuf> {
    let root = resolve_tools_root(tools)?;
    let dir = root.join("ocr").join("models");
    dir.is_dir().then_some(dir)
}

/// Locates the bundled SubtitleEdit OCR dictionaries directory (`tools\subtitleedit\Dictionaries`).
pub fn resolve_se_dictionaries_dir(tools: &HashMap<ToolKind, PathBuf>) -> Option<PathBuf> {
    if let Some(se_bin) = tools.get(&ToolKind::SubtitleEdit) {
        if let Some(se_dir) = se_bin.parent() {
            let direct = se_dir.join("Dictionaries");
            if direct.is_dir() {
                return Some(direct);
            }
        }
    }
    let root = resolve_tools_root(tools)?;
    let dir = root.join("subtitleedit").join("Dictionaries");
    dir.is_dir().then_some(dir)
}

/// Returns true when the optional local Vision-LLM OCR add-on (`GLM-OCR 0.9B Q8_0`
/// + `llama-server.exe`) is completely installed and verified on disk.
pub fn is_vision_llm_addon_installed() -> bool {
    let Some(dir) = nexusmuxer_win32::vision_llm_addon_dir() else {
        return false;
    };
    dir.join("bin").join("llama-server.exe").is_file()
        && dir.join("GLM-OCR-Q8_0.gguf").is_file()
        && dir.join("mmproj-GLM-OCR-Q8_0.gguf").is_file()
        && dir.join("manifest.json").is_file()
}

/// Applies tool-specific runtime environment tweaks:
/// - For rigaya GPU encoders (`NVEncC`, `QSVEncC`, `VCEEncC`), prepends `tools\ffmpeg` to `PATH`.
/// - For SubtitleEdit (`seconv.exe`), prepends sibling `tools\tesseract` to `PATH` if present.
/// - For VapourSynth `vspipe.exe` or embedded `python.exe` (used by `nexmux_ocr.py`),
///   isolates Python from host packages and wires `tools\ocr\pylibs` on `PYTHONPATH`.
pub fn apply_tool_runtime_env(
    cmd: &mut Command,
    tool: ToolKind,
    program: &Path,
    ffmpeg_bin_hint: Option<&Path>,
) {
    let is_embedded_python = program
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("python.exe"));

    if tool == ToolKind::VsPipe || is_embedded_python {
        let mut paths = Vec::new();
        if let Some(bin_dir) = program.parent() {
            paths.push(bin_dir.to_path_buf());
            if tool == ToolKind::VsPipe {
                // tools\vs\Lib\site-packages\vapoursynth\vspipe.exe -> tools\vs
                if let Some(vs_root) = bin_dir
                    .parent()
                    .and_then(|p| p.parent())
                    .and_then(|p| p.parent())
                {
                    if vs_root.is_dir() && !paths.contains(&vs_root.to_path_buf()) {
                        paths.push(vs_root.to_path_buf());
                    }
                }
            }
        }
        if let Some(existing) = std::env::var_os("PATH") {
            for p in std::env::split_paths(&existing) {
                if !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
        cmd.env("PYTHONNOUSERSITE", "1");
        cmd.env("PYTHONDONTWRITEBYTECODE", "1");
        cmd.env_remove("PYTHONHOME");
        if is_embedded_python {
            if let Some(tools_root) = resolve_tools_root_from_tool(program) {
                let pylibs = tools_root.join("ocr").join("pylibs");
                if pylibs.is_dir() {
                    cmd.env("PYTHONPATH", pylibs);
                } else {
                    cmd.env_remove("PYTHONPATH");
                }
            } else {
                cmd.env_remove("PYTHONPATH");
            }
        } else {
            cmd.env_remove("PYTHONPATH");
        }
        return;
    }

    if tool == ToolKind::SubtitleEdit {
        if let Some(tools_root) = resolve_tools_root_from_tool(program) {
            let tess_dir = tools_root.join("tesseract");
            if tess_dir.is_dir() {
                let mut paths = vec![tess_dir];
                if let Some(existing) = std::env::var_os("PATH") {
                    for p in std::env::split_paths(&existing) {
                        if !paths.contains(&p) {
                            paths.push(p);
                        }
                    }
                }
                if let Ok(joined) = std::env::join_paths(paths) {
                    cmd.env("PATH", joined);
                }
            }
        }
        return;
    }

    if !matches!(
        tool,
        ToolKind::NvEncC | ToolKind::QsvEncC | ToolKind::VceEncC
    ) {
        return;
    }

    let ffmpeg_dir = ffmpeg_bin_hint
        .and_then(|p| p.parent())
        .filter(|d| d.is_dir())
        .map(Path::to_path_buf)
        .or_else(|| {
            program
                .parent()
                .and_then(|p| p.parent())
                .map(|tools_root| tools_root.join("ffmpeg"))
                .filter(|d| d.is_dir())
        });

    let Some(ff_dir) = ffmpeg_dir else {
        return;
    };

    let mut paths = vec![ff_dir];
    if let Some(existing) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&existing) {
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
}

async fn query_tool_version(kind: ToolKind, bin_path: &Path) -> Result<String, String> {
    let args: &[&str] = match kind {
        ToolKind::Ffmpeg | ToolKind::Ffprobe | ToolKind::Mp4Box => &["-version"],
        ToolKind::MkvMerge
        | ToolKind::MkvExtract
        | ToolKind::MkvPropEdit
        | ToolKind::DoviTool
        | ToolKind::Hdr10PlusTool
        | ToolKind::NvEncC
        | ToolKind::QsvEncC
        | ToolKind::VceEncC
        | ToolKind::SubtitleEdit
        | ToolKind::Tesseract => &["--version"],
        ToolKind::MediaInfoCli => &["--Version"],
        ToolKind::VsPipe => &["--version"],
        // tsMuxeR prints its version when invoked with no arguments.
        ToolKind::TsMuxer => &[],
        ToolKind::FelBaker | ToolKind::Ffms2 => unreachable!(),
    };

    let mut cmd = Command::new(bin_path);
    cmd.args(args);
    apply_tool_runtime_env(&mut cmd, kind, bin_path, None);

    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| "Timed out while querying version".to_string())?
        .map_err(|e| format!("Failed to launch binary: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");

    let first_relevant = extract_version_line(kind, &combined);

    // tsMuxeR with no arguments may return a non-zero exit code while still printing its version.
    if !output.status.success() && !matches!(kind, ToolKind::TsMuxer) && first_relevant.is_none() {
        return Err(format!(
            "Exit code {:?}: {}",
            output.status.code(),
            combined.trim()
        ));
    }

    first_relevant.ok_or_else(|| "Empty or unrecognized version output".to_string())
}

fn extract_version_line(kind: ToolKind, text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    if lines.is_empty() {
        return None;
    }

    match kind {
        ToolKind::MediaInfoCli => lines
            .iter()
            .find(|l| l.contains("MediaInfoLib"))
            .or_else(|| lines.first())
            .map(|s| (*s).to_string()),
        ToolKind::TsMuxer => lines
            .iter()
            .find(|l| l.to_ascii_lowercase().contains("tsmuxer") || l.contains("version"))
            .or_else(|| lines.first())
            .map(|s| (*s).to_string()),
        ToolKind::VsPipe => lines
            .iter()
            .find(|l| l.to_ascii_lowercase().contains("vapoursynth") || l.contains("Core R"))
            .or_else(|| lines.first())
            .map(|s| (*s).to_string()),
        _ => Some(lines[0].to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_tools_in_isolated_subdir_and_installer_layout() {
        let root = std::env::temp_dir().join(format!(
            "nexmux_tc_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let bin_tools_missing = root.join("bin").join("tools");
        let gpac_dir = root.join("tools").join("gpac");
        std::fs::create_dir_all(&gpac_dir).unwrap();
        let fake_mp4box = gpac_dir.join("MP4Box.exe");
        std::fs::write(&fake_mp4box, b"stub").unwrap();

        let cfg = ToolchainConfig {
            portable_tools_dir: Some(bin_tools_missing),
            overrides: HashMap::new(),
            allow_system_path: false,
        };

        let (src, found) = resolve_binary_path(ToolKind::Mp4Box, &cfg);
        assert_eq!(src, ToolSource::PortableDir);
        assert_eq!(found.as_deref(), Some(fake_mp4box.as_path()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_vapoursynth_and_plugins_in_isolated_vs_dirs() {
        let root = std::env::temp_dir().join(format!(
            "nexmux_vs_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let vs_vp = root.join("vs").join("Lib").join("site-packages").join("vapoursynth");
        let vs_plugins = root.join("vs").join("plugins");
        std::fs::create_dir_all(&vs_vp).unwrap();
        std::fs::create_dir_all(&vs_plugins).unwrap();
        let fake_vspipe = vs_vp.join("vspipe.exe");
        let fake_fel = vs_plugins.join("felbaker.dll");
        let fake_ffms2 = vs_plugins.join("ffms2.dll");
        std::fs::write(&fake_vspipe, b"stub").unwrap();
        std::fs::write(&fake_fel, b"stub").unwrap();
        std::fs::write(&fake_ffms2, b"stub").unwrap();

        let cfg = ToolchainConfig {
            portable_tools_dir: Some(root.clone()),
            overrides: HashMap::new(),
            allow_system_path: false,
        };

        assert_eq!(resolve_binary_path(ToolKind::VsPipe, &cfg).1.as_deref(), Some(fake_vspipe.as_path()));
        assert_eq!(resolve_binary_path(ToolKind::FelBaker, &cfg).1.as_deref(), Some(fake_fel.as_path()));
        assert_eq!(resolve_binary_path(ToolKind::Ffms2, &cfg).1.as_deref(), Some(fake_ffms2.as_path()));
        assert!(!ToolKind::VsPipe.is_required_core());
        assert!(!ToolKind::FelBaker.is_required_core());
        assert!(!ToolKind::Ffms2.is_required_core());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn toolchain_list_uses_mediainfo_cli_without_dead_dll_entry() {
        assert!(ToolKind::ALL.contains(&ToolKind::MediaInfoCli));
        assert_eq!(ToolKind::MediaInfoCli.windows_filename(), "MediaInfo.exe");
        assert!(ToolKind::ALL
            .iter()
            .all(|k| !k.windows_filename().eq_ignore_ascii_case("MediaInfo.dll")));
    }
}
