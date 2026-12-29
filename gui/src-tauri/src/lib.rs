mod ipc_client;
mod ocr_addon;
mod updater;

use ipc_client::{DaemonConnectionInfo, IpcClientManager, IpcCommandError};
use nexusmuxer_protocol::{
    IpcMethod, IpcResult, JobSpec, IPC_NAMED_PIPE, PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tauri::window::{ProgressBarState, ProgressBarStatus};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, RunEvent, State, Theme, WindowEvent};

#[derive(Debug, Clone, Serialize)]
pub struct AppMeta {
    pub app_version: String,
    pub protocol_version: String,
    pub pipe_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub language: Option<String>,
    pub theme: String,
    pub auto_check_updates: bool,
    pub clean_temp_on_failure: bool,
    pub cleanup_policy: String,
    pub scratch_dir: Option<String>,
    pub skipped_update_version: Option<String>,
    pub auto_namer: Option<serde_json::Value>,
    pub default_parallel_cpu: Option<usize>,
    pub default_parallel_gpu: Option<usize>,
    pub settings_path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppSettingsInput {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub auto_check_updates: Option<bool>,
    #[serde(default)]
    pub clean_temp_on_failure: Option<bool>,
    #[serde(default)]
    pub cleanup_policy: Option<String>,
    #[serde(default)]
    pub scratch_dir: Option<String>,
    #[serde(default)]
    pub skipped_update_version: Option<String>,
    #[serde(default)]
    pub auto_namer: Option<serde_json::Value>,
    #[serde(default)]
    pub default_parallel_cpu: Option<usize>,
    #[serde(default)]
    pub default_parallel_gpu: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WindowPlacement {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    maximized: bool,
}

#[derive(Default)]
struct WindowPlacementState(Mutex<Option<WindowPlacement>>);

fn normalize_supported_theme(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "system" => Some("system"),
        "dark" => Some("dark"),
        "light" => Some("light"),
        _ => None,
    }
}

fn normalize_cleanup_policy(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "always_delete" => Some("always_delete"),
        "delete_on_success_keep_on_error" => Some("delete_on_success_keep_on_error"),
        "keep_all_intermediates" => Some("keep_all_intermediates"),
        _ => None,
    }
}

fn theme_pref_to_tauri(theme: &str) -> Option<Theme> {
    match theme {
        "dark" => Some(Theme::Dark),
        "light" => Some(Theme::Light),
        _ => None,
    }
}

fn read_settings_map(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&raw) {
            return map;
        }
    }
    serde_json::Map::new()
}

fn write_settings_map(
    path: &Path,
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create settings directory: {e}"))?;
    }
    let json = serde_json::to_string_pretty(&serde_json::Value::Object(obj.clone()))
        .map_err(|e| format!("Failed to serialize settings JSON: {e}"))?;
    let part_path = path.with_file_name("settings.part.json");
    std::fs::write(&part_path, json)
        .map_err(|e| format!("Failed to write temporary settings file: {e}"))?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&part_path, path)
        .map_err(|e| format!("Failed to commit settings file: {e}"))?;
    Ok(())
}

fn load_window_placement() -> Option<WindowPlacement> {
    let path = resolve_settings_file_path();
    let map = read_settings_map(&path);
    let val = map.get("window")?;
    serde_json::from_value::<WindowPlacement>(val.clone()).ok()
}

fn save_window_placement(placement: &WindowPlacement) {
    let path = resolve_settings_file_path();
    let mut map = read_settings_map(&path);
    if let Ok(val) = serde_json::to_value(placement) {
        map.insert("window".to_string(), val);
        let _ = write_settings_map(&path, &map);
    }
}

fn is_placement_visible(window: &tauri::WebviewWindow, p: &WindowPlacement) -> bool {
    if p.width < 800 || p.height < 500 {
        return false;
    }
    let Ok(monitors) = window.available_monitors() else {
        return false;
    };
    let wx1 = p.x as i64;
    let wy1 = p.y as i64;
    let wx2 = wx1 + p.width as i64;
    let wy2 = wy1 + p.height as i64;

    for mon in monitors {
        let pos = mon.position();
        let size = mon.size();
        let mx1 = pos.x as i64;
        let my1 = pos.y as i64;
        let mx2 = mx1 + size.width as i64;
        let my2 = my1 + size.height as i64;

        let overlap_w = (wx2.min(mx2) - wx1.max(mx1)).max(0);
        let overlap_h = (wy2.min(my2) - wy1.max(my1)).max(0);
        if overlap_w >= 80 && overlap_h >= 80 {
            return true;
        }
    }
    false
}

fn normalize_supported_language(raw: &str) -> Option<&'static str> {
    let clean = raw
        .trim()
        .trim_start_matches('\u{feff}')
        .to_ascii_lowercase();
    if clean.is_empty() {
        return None;
    }
    if clean == "it" || clean == "italian" || clean.starts_with("it-") || clean.starts_with("it_") {
        return Some("it");
    }
    if clean == "en" || clean == "english" || clean.starts_with("en-") || clean.starts_with("en_") {
        return Some("en");
    }
    if clean == "es" || clean == "spanish" || clean.starts_with("es-") || clean.starts_with("es_") {
        return Some("es");
    }
    if clean == "fr" || clean == "french" || clean.starts_with("fr-") || clean.starts_with("fr_") {
        return Some("fr");
    }
    if clean == "pt"
        || clean == "portuguese"
        || clean == "brazilianportuguese"
        || clean.starts_with("pt-")
        || clean.starts_with("pt_")
    {
        return Some("pt");
    }
    if clean == "zh"
        || clean == "chinese"
        || clean == "chinesesimplified"
        || clean.starts_with("zh-")
        || clean.starts_with("zh_")
    {
        return Some("zh");
    }
    if clean == "de" || clean == "german" || clean.starts_with("de-") || clean.starts_with("de_") {
        return Some("de");
    }
    if clean == "ru" || clean == "russian" || clean.starts_with("ru-") || clean.starts_with("ru_") {
        return Some("ru");
    }
    None
}

fn resolve_settings_file_path() -> PathBuf {
    if let Some(data_dir) = nexusmuxer_win32::default_data_dir() {
        return data_dir.join("settings.json");
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("settings.json");
        }
    }
    PathBuf::from("settings.json")
}

fn read_installer_default_language() -> Option<String> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("default-language.txt"));
        }
    }
    for install_dir in nexusmuxer_win32::default_install_dirs() {
        candidates.push(install_dir.join("default-language.txt"));
    }

    for path in candidates {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Some(code) = normalize_supported_language(&raw) {
                return Some(code.to_string());
            }
        }
    }
    None
}

#[tauri::command]
fn get_app_settings() -> AppSettings {
    let settings_path = resolve_settings_file_path();
    let map = read_settings_map(&settings_path);
    let mut language: Option<String> = map
        .get("language")
        .and_then(|v| v.as_str())
        .and_then(normalize_supported_language)
        .map(ToString::to_string);

    if language.is_none() {
        language = read_installer_default_language();
    }

    let theme = map
        .get("theme")
        .and_then(|v| v.as_str())
        .and_then(normalize_supported_theme)
        .unwrap_or("system")
        .to_string();

    let auto_check_updates = map
        .get("auto_check_updates")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let cleanup_policy = map
        .get("cleanup_policy")
        .and_then(|v| v.as_str())
        .and_then(normalize_cleanup_policy)
        .unwrap_or_else(|| {
            if map
                .get("clean_temp_on_failure")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
            {
                "always_delete"
            } else {
                "delete_on_success_keep_on_error"
            }
        })
        .to_string();

    let clean_temp_on_failure = cleanup_policy == "always_delete";

    let scratch_dir = map
        .get("scratch_dir")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let skipped_update_version = map
        .get("skipped_update_version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let auto_namer = map.get("auto_namer").cloned();

    let default_parallel_cpu = map
        .get("default_parallel_cpu")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n >= 1);

    let default_parallel_gpu = map
        .get("default_parallel_gpu")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n >= 1);

    AppSettings {
        language,
        theme,
        auto_check_updates,
        clean_temp_on_failure,
        cleanup_policy,
        scratch_dir,
        skipped_update_version,
        auto_namer,
        default_parallel_cpu,
        default_parallel_gpu,
        settings_path: settings_path.display().to_string(),
    }
}

#[tauri::command]
fn save_app_settings(settings: AppSettingsInput) -> Result<AppSettings, String> {
    let settings_path = resolve_settings_file_path();
    let mut obj = read_settings_map(&settings_path);

    if let Some(raw_lang) = &settings.language {
        let norm_lang = normalize_supported_language(raw_lang)
            .ok_or_else(|| format!("Unsupported language code: '{raw_lang}'"))?;
        obj.insert(
            "language".to_string(),
            serde_json::Value::String(norm_lang.to_string()),
        );
    }

    if let Some(raw_theme) = &settings.theme {
        let norm_theme = normalize_supported_theme(raw_theme)
            .ok_or_else(|| format!("Unsupported theme value: '{raw_theme}'"))?;
        obj.insert(
            "theme".to_string(),
            serde_json::Value::String(norm_theme.to_string()),
        );
    }

    if let Some(auto_check) = settings.auto_check_updates {
        obj.insert(
            "auto_check_updates".to_string(),
            serde_json::Value::Bool(auto_check),
        );
    }

    if let Some(raw_policy) = &settings.cleanup_policy {
        let norm_policy = normalize_cleanup_policy(raw_policy)
            .ok_or_else(|| format!("Unsupported cleanup policy: '{raw_policy}'"))?;
        obj.insert(
            "cleanup_policy".to_string(),
            serde_json::Value::String(norm_policy.to_string()),
        );
        obj.insert(
            "clean_temp_on_failure".to_string(),
            serde_json::Value::Bool(norm_policy == "always_delete"),
        );
    } else if let Some(clean_temp) = settings.clean_temp_on_failure {
        let norm_policy = if clean_temp {
            "always_delete"
        } else {
            "delete_on_success_keep_on_error"
        };
        obj.insert(
            "clean_temp_on_failure".to_string(),
            serde_json::Value::Bool(clean_temp),
        );
        obj.insert(
            "cleanup_policy".to_string(),
            serde_json::Value::String(norm_policy.to_string()),
        );
    }

    if let Some(raw_scratch) = &settings.scratch_dir {
        let trimmed = raw_scratch.trim();
        if trimmed.is_empty() {
            obj.remove("scratch_dir");
        } else {
            obj.insert(
                "scratch_dir".to_string(),
                serde_json::Value::String(trimmed.to_string()),
            );
        }
    }

    if let Some(raw_skipped) = &settings.skipped_update_version {
        let trimmed = raw_skipped.trim();
        if trimmed.is_empty() {
            obj.remove("skipped_update_version");
        } else {
            obj.insert(
                "skipped_update_version".to_string(),
                serde_json::Value::String(trimmed.to_string()),
            );
        }
    }

    if let Some(val) = &settings.auto_namer {
        if val.is_null() {
            obj.remove("auto_namer");
        } else {
            obj.insert("auto_namer".to_string(), val.clone());
        }
    }

    if let Some(cpu) = settings.default_parallel_cpu {
        if cpu == 0 {
            obj.remove("default_parallel_cpu");
        } else {
            obj.insert(
                "default_parallel_cpu".to_string(),
                serde_json::json!(cpu),
            );
        }
    }

    if let Some(gpu) = settings.default_parallel_gpu {
        if gpu == 0 {
            obj.remove("default_parallel_gpu");
        } else {
            obj.insert(
                "default_parallel_gpu".to_string(),
                serde_json::json!(gpu),
            );
        }
    }

    write_settings_map(&settings_path, &obj)?;

    let mut language = obj
        .get("language")
        .and_then(|v| v.as_str())
        .and_then(normalize_supported_language)
        .map(ToString::to_string);
    if language.is_none() {
        language = read_installer_default_language();
    }
    let theme = obj
        .get("theme")
        .and_then(|v| v.as_str())
        .and_then(normalize_supported_theme)
        .unwrap_or("system")
        .to_string();
    let auto_check_updates = obj
        .get("auto_check_updates")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let cleanup_policy = obj
        .get("cleanup_policy")
        .and_then(|v| v.as_str())
        .and_then(normalize_cleanup_policy)
        .unwrap_or_else(|| {
            if obj
                .get("clean_temp_on_failure")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
            {
                "always_delete"
            } else {
                "delete_on_success_keep_on_error"
            }
        })
        .to_string();
    let clean_temp_on_failure = cleanup_policy == "always_delete";
    let scratch_dir = obj
        .get("scratch_dir")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let skipped_update_version = obj
        .get("skipped_update_version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let auto_namer = obj.get("auto_namer").cloned();

    let default_parallel_cpu = obj
        .get("default_parallel_cpu")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n >= 1);

    let default_parallel_gpu = obj
        .get("default_parallel_gpu")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n >= 1);

    Ok(AppSettings {
        language,
        theme,
        auto_check_updates,
        clean_temp_on_failure,
        cleanup_policy,
        scratch_dir,
        skipped_update_version,
        auto_namer,
        default_parallel_cpu,
        default_parallel_gpu,
        settings_path: settings_path.display().to_string(),
    })
}

#[tauri::command]
fn set_taskbar_progress(
    window: tauri::WebviewWindow,
    status: String,
    progress: Option<u64>,
) -> Result<(), String> {
    let pb_status = match status.trim().to_ascii_lowercase().as_str() {
        "normal" => ProgressBarStatus::Normal,
        "indeterminate" => ProgressBarStatus::Indeterminate,
        "paused" => ProgressBarStatus::Paused,
        "error" => ProgressBarStatus::Error,
        _ => ProgressBarStatus::None,
    };
    let clamped = progress.map(|p| p.min(100));
    let state = ProgressBarState {
        status: Some(pb_status),
        progress: if matches!(pb_status, ProgressBarStatus::None | ProgressBarStatus::Indeterminate)
        {
            None
        } else {
            clamped
        },
    };
    window.set_progress_bar(state).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_window_theme(window: tauri::WebviewWindow, theme: String) -> Result<(), String> {
    let norm = normalize_supported_theme(&theme).unwrap_or("system");
    window
        .set_theme(theme_pref_to_tauri(norm))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_system_theme() -> String {
    match nexusmuxer_win32::is_windows_apps_dark_mode() {
        Some(false) => "light".to_string(),
        _ => "dark".to_string(),
    }
}

#[tauri::command]
fn get_app_meta() -> AppMeta {
    AppMeta {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_VERSION.to_string(),
        pipe_name: IPC_NAMED_PIPE.to_string(),
    }
}

#[tauri::command]
async fn ipc_connect_or_start(
    app: AppHandle,
    state: State<'_, Arc<IpcClientManager>>,
) -> Result<DaemonConnectionInfo, IpcCommandError> {
    state.connect_or_start(&app).await
}

#[tauri::command]
async fn ipc_reconnect(
    app: AppHandle,
    state: State<'_, Arc<IpcClientManager>>,
) -> Result<DaemonConnectionInfo, IpcCommandError> {
    state.reconnect(&app).await
}

#[tauri::command]
async fn ipc_call(
    app: AppHandle,
    state: State<'_, Arc<IpcClientManager>>,
    method: IpcMethod,
) -> Result<IpcResult, IpcCommandError> {
    state.call(&app, method).await
}

#[derive(Debug, Clone, Serialize)]
pub struct ExplorerOpenError {
    pub code: &'static str,
    pub path: String,
    pub message: String,
}

enum ExplorerTarget {
    SelectFile(String),
    OpenDir(String),
}

fn strip_extended_prefix(raw: &str) -> String {
    let normalized = raw.replace('/', r"\");
    if let Some(rest) = normalized.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        normalized
    }
}

fn resolve_existing_for_explorer(path: &Path) -> Option<String> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(strip_extended_prefix(&canon.to_string_lossy()));
    }
    if path.is_absolute() && path.exists() {
        return Some(strip_extended_prefix(&path.to_string_lossy()));
    }
    None
}

#[tauri::command]
fn open_path_in_explorer(path: String) -> Result<(), ExplorerOpenError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(ExplorerOpenError {
            code: "PATH_UNREACHABLE",
            path,
            message: "Destination folder is currently unreachable.".to_string(),
        });
    }

    let normalized_input = trimmed.replace('/', r"\");
    let target = Path::new(&normalized_input);

    let resolved = if target.is_file() {
        resolve_existing_for_explorer(target).map(ExplorerTarget::SelectFile)
    } else if target.is_dir() {
        resolve_existing_for_explorer(target).map(ExplorerTarget::OpenDir)
    } else if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() && parent.is_dir() {
            resolve_existing_for_explorer(parent).map(ExplorerTarget::OpenDir)
        } else {
            None
        }
    } else {
        None
    };

    let Some(explorer_target) = resolved else {
        return Err(ExplorerOpenError {
            code: "PATH_UNREACHABLE",
            path: normalized_input.clone(),
            message: format!("Destination folder is currently unreachable: {normalized_input}"),
        });
    };

    let mut cmd = Command::new("explorer.exe");

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        match explorer_target {
            ExplorerTarget::SelectFile(file_path) => {
                let safe_path = file_path.replace('"', "");
                cmd.raw_arg(format!("/select,\"{safe_path}\""));
            }
            ExplorerTarget::OpenDir(dir_path) => {
                let safe_path = dir_path.replace('"', "");
                if safe_path.ends_with('\\') && !safe_path.contains(' ') {
                    cmd.raw_arg(safe_path);
                } else {
                    let trimmed_dir = safe_path.trim_end_matches('\\');
                    cmd.raw_arg(format!("\"{trimmed_dir}\""));
                }
            }
        }
        cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);
    }

    #[cfg(not(windows))]
    {
        match explorer_target {
            ExplorerTarget::SelectFile(file_path) => {
                cmd.arg(format!("/select,{file_path}"));
            }
            ExplorerTarget::OpenDir(dir_path) => {
                cmd.arg(dir_path);
            }
        }
    }

    cmd.spawn().map_err(|e| ExplorerOpenError {
        code: "SPAWN_FAILED",
        path: normalized_input,
        message: format!("Failed to open File Explorer: {e}"),
    })?;
    Ok(())
}

#[tauri::command]
fn save_job_spec_file(path: String, spec: JobSpec) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&spec)
        .map_err(|e| format!("Failed to serialize JobSpec: {e}"))?;
    std::fs::write(&path, json).map_err(|e| format!("Failed to write file '{path}': {e}"))
}

#[tauri::command]
fn load_job_spec_file(path: String) -> Result<JobSpec, String> {
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read file '{path}': {e}"))?;
    serde_json::from_str::<JobSpec>(&raw)
        .map_err(|e| format!("Invalid JobSpec JSON file: {e}"))
}

#[tauri::command]
async fn shutdown_owned_daemon(
    state: State<'_, Arc<IpcClientManager>>,
    force: bool,
) -> Result<bool, String> {
    state.shutdown_owned_daemon_if_idle(force).await
}

#[tauri::command]
async fn check_for_updates(manual: bool) -> Result<updater::UpdateCheckResult, String> {
    let settings = get_app_settings();
    let auto_enabled = settings.auto_check_updates;
    let skipped = settings.skipped_update_version;
    tokio::task::spawn_blocking(move || updater::check_for_updates(manual, auto_enabled, skipped))
        .await
        .map_err(|e| format!("Update check task failed: {e}"))?
}

#[tauri::command]
async fn download_and_install_update(
    app: AppHandle,
    updater_state: State<'_, Arc<updater::UpdaterState>>,
    ipc_state: State<'_, Arc<IpcClientManager>>,
    release: updater::UpdateReleaseInfo,
) -> Result<updater::UpdateInstallResult, String> {
    let state_arc = Arc::clone(updater_state.inner());
    let app_clone = app.clone();
    let result = tokio::task::spawn_blocking(move || {
        updater::download_and_install_update(&app_clone, &state_arc, release)
    })
    .await
    .map_err(|e| format!("Update download task failed: {e}"))??;

    if result.launched_installer {
        let _ = ipc_state.shutdown_owned_daemon_if_idle(false).await;
        let app_exit = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            app_exit.exit(0);
        });
    }

    Ok(result)
}

#[tauri::command]
fn cancel_update_download(updater_state: State<'_, Arc<updater::UpdaterState>>) {
    updater_state.request_cancel();
}

#[tauri::command]
async fn open_release_url(url: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || updater::open_release_url(&url))
        .await
        .map_err(|e| format!("Failed to open release URL task: {e}"))?
}

#[tauri::command]
fn get_vision_llm_addon_status(
    addon_state: State<'_, Arc<ocr_addon::OcrAddonState>>,
) -> ocr_addon::VisionLlmAddonStatus {
    ocr_addon::get_status(&addon_state)
}

#[tauri::command]
async fn install_vision_llm_addon(
    app: AppHandle,
    addon_state: State<'_, Arc<ocr_addon::OcrAddonState>>,
) -> Result<ocr_addon::VisionLlmAddonStatus, String> {
    let app_clone = app.clone();
    let st = Arc::clone(addon_state.inner());
    tokio::task::spawn_blocking(move || ocr_addon::install_addon(&app_clone, &st))
        .await
        .map_err(|e| format!("Vision-LLM install task failed: {e}"))?
}

#[tauri::command]
fn cancel_vision_llm_addon_install(addon_state: State<'_, Arc<ocr_addon::OcrAddonState>>) {
    addon_state.request_cancel();
}

#[tauri::command]
fn uninstall_vision_llm_addon(
    addon_state: State<'_, Arc<ocr_addon::OcrAddonState>>,
) -> Result<ocr_addon::VisionLlmAddonStatus, String> {
    ocr_addon::uninstall_addon(&addon_state)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Session mutex held for the lifetime of the GUI: the Inno Setup installer/uninstaller
    // uses it to detect an open window (the daemon uses APP_MUTEX_NAME).
    let _gui_mutex = nexusmuxer_win32::Win32AppMutex::acquire(nexusmuxer_protocol::GUI_MUTEX_NAME).ok();

    let ipc_manager = Arc::new(IpcClientManager::default());
    let placement_state = Arc::new(WindowPlacementState::default());
    let updater_state = Arc::new(updater::UpdaterState::default());
    let ocr_addon_state = Arc::new(ocr_addon::OcrAddonState::default());

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(ipc_manager)
        .manage(placement_state)
        .manage(updater_state)
        .manage(ocr_addon_state)
        .setup(|app| {
            // Local filesystem cleanup only (zero network traffic).
            updater::cleanup_stale_update_files();

            if let Some(win) = app.get_webview_window("main") {
                let settings = get_app_settings();
                let _ = win.set_theme(theme_pref_to_tauri(&settings.theme));

                if let Some(p) = load_window_placement() {
                    if is_placement_visible(&win, &p) {
                        let _ = win.set_size(PhysicalSize::new(p.width, p.height));
                        let _ = win.set_position(PhysicalPosition::new(p.x, p.y));
                        if p.maximized {
                            let _ = win.maximize();
                        }
                        let st = app.state::<Arc<WindowPlacementState>>();
                        if let Ok(mut guard) = st.0.lock() {
                            *guard = Some(p);
                        };
                    }
                }

                let _ = win.show();
                let _ = win.set_focus();
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    if window.is_minimized().unwrap_or(false) {
                        return;
                    }
                    let is_max = window.is_maximized().unwrap_or(false);
                    let st = window.state::<Arc<WindowPlacementState>>();
                    if let Ok(mut guard) = st.0.lock() {
                        if is_max {
                            if let Some(existing) = guard.as_mut() {
                                existing.maximized = true;
                            }
                        } else if let (Ok(pos), Ok(size)) =
                            (window.outer_position(), window.inner_size())
                        {
                            if size.width >= 800 && size.height >= 500 {
                                *guard = Some(WindowPlacement {
                                    x: pos.x,
                                    y: pos.y,
                                    width: size.width,
                                    height: size.height,
                                    maximized: false,
                                });
                            }
                        }
                    };
                }
                WindowEvent::CloseRequested { .. } => {
                    let st = window.state::<Arc<WindowPlacementState>>();
                    let to_save = if let Ok(guard) = st.0.lock() {
                        guard.clone()
                    } else {
                        None
                    };
                    let final_placement = to_save.or_else(|| {
                        if window.is_minimized().unwrap_or(false) {
                            return None;
                        }
                        let is_max = window.is_maximized().unwrap_or(false);
                        let pos = window.outer_position().ok()?;
                        let size = window.inner_size().ok()?;
                        if size.width >= 800 && size.height >= 500 {
                            Some(WindowPlacement {
                                x: pos.x,
                                y: pos.y,
                                width: size.width,
                                height: size.height,
                                maximized: is_max,
                            })
                        } else {
                            None
                        }
                    });
                    if let Some(p) = final_placement {
                        save_window_placement(&p);
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_app_meta,
            get_app_settings,
            save_app_settings,
            set_taskbar_progress,
            set_window_theme,
            get_system_theme,
            ipc_connect_or_start,
            ipc_reconnect,
            ipc_call,
            open_path_in_explorer,
            save_job_spec_file,
            load_job_spec_file,
            shutdown_owned_daemon,
            check_for_updates,
            download_and_install_update,
            cancel_update_download,
            open_release_url,
            get_vision_llm_addon_status,
            install_vision_llm_addon,
            cancel_vision_llm_addon_install,
            uninstall_vision_llm_addon,
        ])
        .build(tauri::generate_context!())
        .expect("Failed to initialize NexusMuxer Tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            let mgr = Arc::clone(app_handle.state::<Arc<IpcClientManager>>().inner());
            tauri::async_runtime::block_on(async move {
                let _ = mgr.shutdown_owned_daemon_if_idle(false).await;
            });
        }
    });
}
