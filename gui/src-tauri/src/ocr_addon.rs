//! Optional local AI Vision-LLM OCR add-on manager (`GLM-OCR 0.9B Q8_0` + `llama.cpp`).
//!
//! Security & reliability guarantees:
//! - Downloaded only on explicit user action (zero background network traffic).
//! - Native Windows WinHTTP HTTPS-only streaming (TLS 1.2 / 1.3 + OS certificate store
//!   and revocation checking) with strict redirect host allowlists (max 8 hops, never HTTP).
//! - Mandatory SHA-256 verification before committing every file atomically.
//! - Pre-flight free disk space check via `GetDiskFreeSpaceExW` before downloading.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use url::Url;

pub const OCR_ADDON_PROGRESS_EVENT: &str = "nexusmuxer://ocr-addon-progress";

pub const VISION_LLM_MODEL_ID: &str = "glm-ocr-0.9b-q8_0";
pub const VISION_LLM_MODEL_NAME: &str = "GLM-OCR 0.9B (Q8_0)";
pub const LLAMA_CPP_VERSION: &str = "b13791";

struct AddonAsset {
    filename: &'static str,
    url: &'static str,
    sha256: &'static str,
    expected_bytes: u64,
    is_llama_zip: bool,
}

const ASSETS: &[AddonAsset] = &[
    AddonAsset {
        filename: "llama-b13791-bin-win-vulkan-x64.zip",
        url: "https://github.com/ggml-org/llama.cpp/releases/download/b13791/llama-b13791-bin-win-vulkan-x64.zip",
        sha256: "8b8e6a763365fbc0a1cbe3d782defa2e6dcc46b00cc744d49846df38b7ef238f",
        expected_bytes: 31_223_593,
        is_llama_zip: true,
    },
    AddonAsset {
        filename: "GLM-OCR-Q8_0.gguf",
        url: "https://huggingface.co/ggml-org/GLM-OCR-GGUF/resolve/main/GLM-OCR-Q8_0.gguf",
        sha256: "45bc244a6446aff850521dc41f18bc8d7105ad5f0c2c8c28af04e7cc4f4d50b1",
        expected_bytes: 950_433_408,
        is_llama_zip: false,
    },
    AddonAsset {
        filename: "mmproj-GLM-OCR-Q8_0.gguf",
        url: "https://huggingface.co/ggml-org/GLM-OCR-GGUF/resolve/main/mmproj-GLM-OCR-Q8_0.gguf",
        sha256: "9c4b58e33e316ed142eb5dcb41abec3844d3e6e5dc361ffb782c3fa9d175141f",
        expected_bytes: 484_403_648,
        is_llama_zip: false,
    },
];

const TOTAL_DOWNLOAD_BYTES: u64 = 31_223_593 + 950_433_408 + 484_403_648;
const MIN_REQUIRED_FREE_BYTES: u64 = 2_200 * 1024 * 1024; // ~2.2 GiB
const MAX_REDIRECTS: usize = 8;
const DOWNLOAD_CHUNK_BYTES: usize = 256 * 1024;
const SPEED_EMA_ALPHA: f64 = 0.3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisionLlmAddonStatus {
    pub installed: bool,
    pub model_id: String,
    pub model_name: String,
    pub llama_version: String,
    pub storage_dir: String,
    pub disk_bytes: u64,
    pub download_bytes: u64,
    pub in_progress: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OcrAddonProgressEvent {
    pub stage: &'static str,
    pub current_file: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f64,
    pub speed_mb_s: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AddonManifest {
    model_id: String,
    model_name: String,
    llama_version: String,
    files: Vec<ManifestFile>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ManifestFile {
    filename: String,
    sha256: String,
    bytes: u64,
}

#[derive(Default)]
pub struct OcrAddonState {
    pub cancel_flag: Arc<AtomicBool>,
    pub in_progress: Arc<AtomicBool>,
}

impl OcrAddonState {
    pub fn request_cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }
}

struct InProgressGuard(Arc<AtomicBool>);
impl Drop for InProgressGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn addon_dir() -> Result<PathBuf, String> {
    nexusmuxer_win32::vision_llm_addon_dir()
        .ok_or_else(|| "Unable to resolve local Vision-LLM storage directory.".to_string())
}

pub fn get_status(state: &OcrAddonState) -> VisionLlmAddonStatus {
    let dir = nexusmuxer_win32::vision_llm_addon_dir().unwrap_or_default();
    let installed = !dir.as_os_str().is_empty()
        && dir.join("bin").join("llama-server.exe").is_file()
        && dir.join("GLM-OCR-Q8_0.gguf").is_file()
        && dir.join("mmproj-GLM-OCR-Q8_0.gguf").is_file()
        && dir.join("manifest.json").is_file();
    let disk_bytes = if installed || dir.is_dir() {
        dir_size_bytes(&dir)
    } else {
        0
    };
    VisionLlmAddonStatus {
        installed,
        model_id: VISION_LLM_MODEL_ID.to_string(),
        model_name: VISION_LLM_MODEL_NAME.to_string(),
        llama_version: LLAMA_CPP_VERSION.to_string(),
        storage_dir: dir.display().to_string(),
        disk_bytes,
        download_bytes: TOTAL_DOWNLOAD_BYTES,
        in_progress: state.in_progress.load(Ordering::SeqCst),
    }
}

fn emit_progress(
    app: &AppHandle,
    stage: &'static str,
    current_file: &str,
    downloaded_bytes: u64,
    speed_mb_s: Option<f64>,
) {
    let percent = ((downloaded_bytes as f64 / TOTAL_DOWNLOAD_BYTES as f64) * 100.0).clamp(0.0, 100.0);
    let _ = app.emit(
        OCR_ADDON_PROGRESS_EVENT,
        OcrAddonProgressEvent {
            stage,
            current_file: current_file.to_string(),
            downloaded_bytes,
            total_bytes: TOTAL_DOWNLOAD_BYTES,
            percent,
            speed_mb_s,
        },
    );
}

fn file_sha256_lower(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn is_allowed_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    if matches!(
        h.as_str(),
        "github.com"
            | "huggingface.co"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "github-releases.githubusercontent.com"
    ) {
        return true;
    }
    h.ends_with(".githubusercontent.com")
        || h.ends_with(".huggingface.co")
        || h.ends_with(".hf.co")
}

fn validate_https_url(raw: &str) -> Result<Url, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("Invalid download URL '{raw}': {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!("Refusing non-HTTPS URL: {raw}"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Refusing URL with embedded credentials.".to_string());
    }
    if let Some(port) = parsed.port() {
        if port != 443 {
            return Err(format!("Refusing non-default HTTPS port {port}."));
        }
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "Download URL is missing host.".to_string())?;
    if !is_allowed_host(host) {
        return Err(format!("Disallowed download host: {host}"));
    }
    Ok(parsed)
}

#[cfg(windows)]
fn download_file_winhttp(
    start_url: &str,
    part_path: &Path,
    cancel_flag: &AtomicBool,
    mut on_chunk: impl FnMut(u64, Option<f64>),
) -> Result<(u64, String), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
        WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_REDIRECTS,
        WINHTTP_ENABLE_SSL_REVOCATION, WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
        WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3, WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_OPTION_ENABLE_FEATURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS,
        WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    };

    struct HandleGuard(*mut c_void);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let mut current_url = validate_https_url(start_url)?;
    let agent_w = to_wide_null("NexusMuxer-OcrAddon/1.8");
    let session = HandleGuard(unsafe {
        WinHttpOpen(
            agent_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err("Failed to initialize WinHTTP session.".to_string());
    }
    unsafe {
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
        let protocols: u32 =
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
        WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            std::ptr::addr_of!(protocols).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
        let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            std::ptr::addr_of!(redirect_policy).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
    }

    for _hop in 0..=MAX_REDIRECTS {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err("CANCELLED".to_string());
        }
        let host = current_url
            .host_str()
            .ok_or_else(|| "URL missing host.".to_string())?;
        let mut target = current_url.path().to_string();
        if let Some(q) = current_url.query() {
            target.push('?');
            target.push_str(q);
        }
        if target.is_empty() {
            target.push('/');
        }

        let host_w = to_wide_null(host);
        let verb_w = to_wide_null("GET");
        let target_w = to_wide_null(&target);

        let conn = HandleGuard(unsafe { WinHttpConnect(session.0, host_w.as_ptr(), 443, 0) });
        if conn.0.is_null() {
            return Err(format!("WinHTTP failed to connect to {host}."));
        }

        let req = HandleGuard(unsafe {
            WinHttpOpenRequest(
                conn.0,
                verb_w.as_ptr(),
                target_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        });
        if req.0.is_null() {
            return Err(format!("WinHTTP failed to open request for {host}."));
        }

        unsafe {
            let disable_redir: u32 = WINHTTP_DISABLE_REDIRECTS;
            WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                std::ptr::addr_of!(disable_redir).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
            let enable_rev: u32 = WINHTTP_ENABLE_SSL_REVOCATION;
            WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_ENABLE_FEATURE,
                std::ptr::addr_of!(enable_rev).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }

        let sent = unsafe {
            WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0)
        };
        if sent == 0 {
            return Err(format!("WinHTTP send failed for {host}."));
        }
        let recv = unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) };
        if recv == 0 {
            return Err(format!("WinHTTP receive failed for {host}."));
        }

        let mut status_buf = [0u16; 16];
        let mut status_len = (status_buf.len() * 2) as u32;
        let ok_status = unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE,
                std::ptr::null(),
                status_buf.as_mut_ptr().cast::<c_void>(),
                &mut status_len,
                std::ptr::null_mut(),
            )
        };
        if ok_status == 0 {
            return Err("Failed to read HTTP status code.".to_string());
        }
        let status_code: u32 = String::from_utf16_lossy(&status_buf[..(status_len as usize / 2)])
            .trim()
            .parse()
            .map_err(|_| "Invalid HTTP status code.".to_string())?;

        if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            let mut loc_buf = vec![0u16; 4096];
            let mut loc_len = (loc_buf.len() * 2) as u32;
            let ok_loc = unsafe {
                WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_LOCATION,
                    std::ptr::null(),
                    loc_buf.as_mut_ptr().cast::<c_void>(),
                    &mut loc_len,
                    std::ptr::null_mut(),
                )
            };
            if ok_loc == 0 {
                return Err(format!("Redirect HTTP {status_code} missing Location header."));
            }
            let loc = String::from_utf16_lossy(&loc_buf[..(loc_len as usize / 2)]);
            let next_raw = if loc.starts_with("http://") || loc.starts_with("https://") {
                loc
            } else {
                current_url
                    .join(&loc)
                    .map_err(|e| format!("Invalid relative redirect '{loc}': {e}"))?
                    .to_string()
            };
            current_url = validate_https_url(&next_raw)?;
            continue;
        }

        if status_code != 200 {
            return Err(format!("Server returned HTTP {status_code} for {host}."));
        }

        if let Some(parent) = part_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
        }
        let file = File::create(part_path)
            .map_err(|e| format!("Failed to create {}: {e}", part_path.display()))?;
        let mut writer = BufWriter::with_capacity(2 * 1024 * 1024, file);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
        let mut downloaded: u64 = 0;
        let started = Instant::now();
        let mut last_emit = Instant::now();
        let mut last_bytes: u64 = 0;
        let mut ema_speed: Option<f64> = None;

        loop {
            if cancel_flag.load(Ordering::SeqCst) {
                drop(writer);
                let _ = fs::remove_file(part_path);
                return Err("CANCELLED".to_string());
            }
            let mut bytes_read: u32 = 0;
            let ok_read = unsafe {
                WinHttpReadData(
                    req.0,
                    buf.as_mut_ptr().cast::<c_void>(),
                    buf.len() as u32,
                    &mut bytes_read,
                )
            };
            if ok_read == 0 {
                drop(writer);
                let _ = fs::remove_file(part_path);
                return Err("Network read failed during Vision-LLM download.".to_string());
            }
            if bytes_read == 0 {
                break;
            }
            let slice = &buf[..bytes_read as usize];
            writer
                .write_all(slice)
                .map_err(|e| format!("Disk write failed: {e}"))?;
            hasher.update(slice);
            downloaded = downloaded.saturating_add(bytes_read as u64);

            let now = Instant::now();
            if now.duration_since(last_emit) >= Duration::from_millis(200) {
                let dt = now.duration_since(last_emit).as_secs_f64().max(0.001);
                let inst_mb_s = ((downloaded - last_bytes) as f64 / (1024.0 * 1024.0)) / dt;
                ema_speed = Some(match ema_speed {
                    Some(prev) => prev * (1.0 - SPEED_EMA_ALPHA) + inst_mb_s * SPEED_EMA_ALPHA,
                    None => inst_mb_s,
                });
                last_emit = now;
                last_bytes = downloaded;
                on_chunk(downloaded, ema_speed);
            }
        }

        writer
            .flush()
            .map_err(|e| format!("Disk flush failed: {e}"))?;
        let total_dt = started.elapsed().as_secs_f64().max(0.001);
        let avg_speed = (downloaded as f64 / (1024.0 * 1024.0)) / total_dt;
        on_chunk(downloaded, ema_speed.or(Some(avg_speed)));

        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        return Ok((downloaded, hex));
    }

    Err(format!("Exceeded maximum redirect hops ({MAX_REDIRECTS})."))
}

#[cfg(not(windows))]
fn download_file_winhttp(
    _start_url: &str,
    _part_path: &Path,
    _cancel_flag: &AtomicBool,
    _on_chunk: impl FnMut(u64, Option<f64>),
) -> Result<(u64, String), String> {
    Err("Vision-LLM add-on installer is only supported on Windows.".to_string())
}

fn extract_llama_zip(zip_path: &Path, bin_dir: &Path) -> Result<(), String> {
    if bin_dir.is_dir() {
        let _ = fs::remove_dir_all(bin_dir);
    }
    fs::create_dir_all(bin_dir)
        .map_err(|e| format!("Failed to create {}: {e}", bin_dir.display()))?;

    let file = File::open(zip_path)
        .map_err(|e| format!("Failed to open archive {}: {e}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Failed to read llama.cpp zip archive: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Zip entry error: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .enclosed_name()
            .and_then(|p| p.file_name().map(|n| n.to_os_string()));
        let Some(fname) = name else {
            continue;
        };
        let fname_str = fname.to_string_lossy().to_ascii_lowercase();
        let keep = fname_str == "llama-server.exe" || fname_str.ends_with(".dll");
        if !keep {
            continue;
        }
        let out_path = bin_dir.join(&fname);
        let mut out_file = File::create(&out_path)
            .map_err(|e| format!("Failed to extract {}: {e}", out_path.display()))?;
        std::io::copy(&mut entry, &mut out_file)
            .map_err(|e| format!("Failed to copy {}: {e}", out_path.display()))?;
    }

    if !bin_dir.join("llama-server.exe").is_file() {
        return Err("Extracted llama.cpp archive did not contain llama-server.exe.".to_string());
    }
    Ok(())
}

pub fn install_addon(app: &AppHandle, state: &OcrAddonState) -> Result<VisionLlmAddonStatus, String> {
    if state
        .in_progress
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("Vision-LLM installation is already in progress.".to_string());
    }
    let _guard = InProgressGuard(Arc::clone(&state.in_progress));
    state.cancel_flag.store(false, Ordering::SeqCst);

    let dir = addon_dir()?;
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create add-on directory {}: {e}", dir.display()))?;

    if let Ok(free) = nexusmuxer_win32::free_disk_space_bytes(&dir) {
        if free < MIN_REQUIRED_FREE_BYTES {
            return Err(format!(
                "Not enough free disk space for Vision-LLM add-on (requires at least 2.2 GB free on {}).",
                dir.display()
            ));
        }
    }

    let mut completed_bytes: u64 = 0;
    let mut manifest_files: Vec<ManifestFile> = Vec::with_capacity(ASSETS.len());

    for asset in ASSETS {
        if state.cancel_flag.load(Ordering::SeqCst) {
            emit_progress(app, "cancelled", asset.filename, completed_bytes, None);
            return Err("Vision-LLM installation cancelled.".to_string());
        }

        let final_path = dir.join(asset.filename);
        let part_path = dir.join(format!("{}.part", asset.filename));

        let mut already_valid = false;
        if final_path.is_file() {
            emit_progress(app, "verifying", asset.filename, completed_bytes, None);
            if let Ok(actual) = file_sha256_lower(&final_path) {
                if actual == asset.sha256 {
                    already_valid = true;
                }
            }
        } else if asset.is_llama_zip && dir.join("bin").join("llama-server.exe").is_file() {
            // Skip re-downloading llama zip only if manifest already confirms matching version.
            if let Ok(raw) = fs::read_to_string(dir.join("manifest.json")) {
                if let Ok(m) = serde_json::from_str::<AddonManifest>(&raw) {
                    if m.llama_version == LLAMA_CPP_VERSION {
                        already_valid = true;
                    }
                }
            }
        }

        if already_valid {
            completed_bytes = completed_bytes.saturating_add(asset.expected_bytes);
            manifest_files.push(ManifestFile {
                filename: asset.filename.to_string(),
                sha256: asset.sha256.to_string(),
                bytes: asset.expected_bytes,
            });
            emit_progress(app, "verifying", asset.filename, completed_bytes, None);
            continue;
        }

        emit_progress(app, "downloading", asset.filename, completed_bytes, None);
        let base_done = completed_bytes;
        let dl_res = download_file_winhttp(
            asset.url,
            &part_path,
            &state.cancel_flag,
            |file_bytes, speed| {
                emit_progress(
                    app,
                    "downloading",
                    asset.filename,
                    base_done.saturating_add(file_bytes),
                    speed,
                );
            },
        );
        let (dl_bytes, actual_sha) = match dl_res {
            Ok(pair) => pair,
            Err(e) if e == "CANCELLED" => {
                emit_progress(app, "cancelled", asset.filename, completed_bytes, None);
                return Err("Vision-LLM installation cancelled.".to_string());
            }
            Err(e) => return Err(format!("Failed downloading {}: {e}", asset.filename)),
        };

        emit_progress(
            app,
            "verifying",
            asset.filename,
            base_done.saturating_add(dl_bytes),
            None,
        );
        if actual_sha != asset.sha256 {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "SHA-256 verification failed for {} (expected {}, got {}).",
                asset.filename, asset.sha256, actual_sha
            ));
        }

        if asset.is_llama_zip {
            emit_progress(
                app,
                "extracting",
                asset.filename,
                base_done.saturating_add(dl_bytes),
                None,
            );
            extract_llama_zip(&part_path, &dir.join("bin"))?;
            let _ = fs::remove_file(&part_path);
        } else {
            if final_path.exists() {
                let _ = fs::remove_file(&final_path);
            }
            fs::rename(&part_path, &final_path)
                .map_err(|e| format!("Failed to commit {}: {e}", final_path.display()))?;
        }

        completed_bytes = base_done.saturating_add(asset.expected_bytes);
        manifest_files.push(ManifestFile {
            filename: asset.filename.to_string(),
            sha256: asset.sha256.to_string(),
            bytes: dl_bytes,
        });
    }

    let manifest = AddonManifest {
        model_id: VISION_LLM_MODEL_ID.to_string(),
        model_name: VISION_LLM_MODEL_NAME.to_string(),
        llama_version: LLAMA_CPP_VERSION.to_string(),
        files: manifest_files,
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("Failed to serialize add-on manifest: {e}"))?;
    let manifest_part = dir.join("manifest.part.json");
    let manifest_final = dir.join("manifest.json");
    fs::write(&manifest_part, manifest_json)
        .map_err(|e| format!("Failed to write add-on manifest: {e}"))?;
    if manifest_final.exists() {
        let _ = fs::remove_file(&manifest_final);
    }
    fs::rename(&manifest_part, &manifest_final)
        .map_err(|e| format!("Failed to commit add-on manifest: {e}"))?;

    emit_progress(app, "completed", VISION_LLM_MODEL_NAME, TOTAL_DOWNLOAD_BYTES, None);
    Ok(get_status(state))
}

pub fn uninstall_addon(state: &OcrAddonState) -> Result<VisionLlmAddonStatus, String> {
    if state.in_progress.load(Ordering::SeqCst) {
        return Err("Cannot uninstall while Vision-LLM installation is in progress.".to_string());
    }
    let dir = addon_dir()?;
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("Failed to remove Vision-LLM add-on directory {}: {e}", dir.display()))?;
    }
    if let Some(ocr_models_dir) = dir.parent() {
        if fs::remove_dir(ocr_models_dir).is_ok() {
            if let Some(nexus_local_dir) = ocr_models_dir.parent() {
                let _ = fs::remove_dir(nexus_local_dir);
            }
        }
    }
    Ok(get_status(state))
}
