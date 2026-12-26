//! Secure, opt-out GitHub Releases update checker and verified installer launcher.
//!
//! Security guarantees:
//! - Zero network activity when automatic update checks are disabled: WinHTTP handles
//!   are never initialized until an explicit check or download begins, and every handle
//!   is closed deterministically via RAII on completion.
//! - HTTPS-only (TLS 1.2 / 1.3 via native Windows WinHTTP + OS certificate store and
//!   revocation checking).
//! - Manual redirect validation against strict GitHub host allowlists (max 5 hops,
//!   never downgrading to HTTP, never forwarding GitHub API headers to CDN hosts).
//! - Mandatory SHA-256 verification against `SHA256SUMS.txt` using constant-time digest
//!   comparison before committing or executing any downloaded file.
//! - Authenticode verification via Win32 `WinVerifyTrust` before launching installers
//!   (rejects tampered digests, revoked certificates, or explicit distrust).

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use url::Url;

pub const UPDATE_PROGRESS_EVENT: &str = "nexusmuxer://update-progress";

pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/edoflore/nexusmuxer/releases/latest";
pub const GITHUB_LATEST_RELEASE_WEB_URL: &str =
    "https://github.com/edoflore/nexusmuxer/releases/latest";
pub const GITHUB_RELEASE_PAGE_PREFIX: &str = "https://github.com/edoflore/nexusmuxer/releases";
pub const GITHUB_ASSET_DOWNLOAD_PREFIX: &str =
    "https://github.com/edoflore/nexusmuxer/releases/download/";

const ALLOWED_API_HOSTS: &[&str] = &["api.github.com"];
const ALLOWED_RELEASE_PAGE_HOSTS: &[&str] = &["github.com"];
const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

const MAX_METADATA_BYTES: u64 = 1024 * 1024; // 1 MiB
const MAX_CHECKSUMS_BYTES: u64 = 64 * 1024; // 64 KiB
const MAX_ASSET_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
const MIN_FREE_DISK_MARGIN_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB
const MAX_REDIRECTS: usize = 5;
const STREAM_CHUNK_BYTES: usize = 256 * 1024;
const DOWNLOAD_READ_CHUNK_BYTES: usize = 256 * 1024; // 256 KiB reader chunks
const DOWNLOAD_FILE_BUF_BYTES: usize = 2 * 1024 * 1024; // 2 MiB BufWriter buffer
const DOWNLOAD_POOL_BUFFERS: usize = 16; // 4 MiB bounded in-flight memory pool
const SPEED_WINDOW: Duration = Duration::from_millis(1500);
const SPEED_WARMUP_SECS: f64 = 0.25;
const SPEED_EMA_ALPHA: f64 = 0.35;
const CHECKSUMS_FILENAME: &str = "SHA256SUMS.txt";
const RELEASE_CACHE_FILENAME: &str = "latest-release-cache.json";
const MAX_ETAG_LEN: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    Installed,
    Portable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthenticodeStatus {
    Trusted,
    SelfSigned,
    Unsigned,
    NotApplicable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub release_name: String,
    pub body: String,
    pub published_at: Option<String>,
    pub html_url: String,
    pub install_kind: InstallKind,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub checksums_url: Option<String>,
    pub can_auto_install: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckResult {
    pub status: &'static str,
    pub current_version: String,
    pub install_kind: InstallKind,
    pub release: Option<UpdateReleaseInfo>,
    pub skipped: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateProgressEvent {
    pub stage: &'static str,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<f64>,
    pub speed_mb_s: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInstallResult {
    pub launched_installer: bool,
    pub file_path: String,
    pub sha256: String,
    pub authenticode_status: AuthenticodeStatus,
}

#[derive(Default)]
pub struct UpdaterState {
    pub cancel_flag: Arc<AtomicBool>,
    pub in_progress: Arc<AtomicBool>,
}

impl UpdaterState {
    pub fn request_cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }
}

struct InProgressGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for InProgressGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

pub fn current_app_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0))
}

pub fn detect_install_kind() -> InstallKind {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("unins000.exe").is_file() {
                return InstallKind::Installed;
            }
        }
    }
    InstallKind::Portable
}

fn canonical_asset_filename(ver: &Version, install_kind: InstallKind) -> String {
    match install_kind {
        InstallKind::Installed => format!("NexusMuxer-v{ver}-Setup.exe"),
        InstallKind::Portable => format!("NexusMuxer-v{ver}-Portable-x64.zip"),
    }
}

fn updates_cache_dir() -> Result<PathBuf, String> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(local).join("NexusMuxer").join("updates"));
    }
    if let Some(data) = nexusmuxer_win32::default_data_dir() {
        return Ok(data.join("updates"));
    }
    Err("Unable to resolve local application directory for updates.".to_string())
}

fn parse_version_from_cached_filename(name: &str) -> Option<Version> {
    let rest = name.strip_prefix("NexusMuxer-v")?;
    let ver_str = rest
        .strip_suffix("-Setup.exe")
        .or_else(|| rest.strip_suffix("-Portable-x64.zip"))?;
    Version::parse(ver_str).ok()
}

/// Pure local filesystem cleanup invoked at startup: removes leftover `.part` files
/// and previously downloaded installers/archives that are not newer than the running version.
pub fn cleanup_stale_update_files() {
    let Ok(dir) = updates_cache_dir() else {
        return;
    };
    if !dir.is_dir() {
        return;
    }
    let current = current_app_version();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.contains(".part") {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if let Some(ver) = parse_version_from_cached_filename(name) {
            if ver <= current {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn parse_release_semver(tag_name: &str) -> Option<Version> {
    let trimmed = tag_name.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    Version::parse(stripped).ok()
}

pub fn validate_https_url(
    raw: &str,
    allowed_hosts: &[&str],
    required_prefix: Option<&str>,
) -> Result<Url, String> {
    let parsed = Url::parse(raw.trim()).map_err(|e| format!("Invalid URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("Refusing non-HTTPS URL for update operation.".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Refusing URL containing embedded credentials.".to_string());
    }
    if !matches!(parsed.port(), None | Some(443)) {
        return Err("Refusing URL using a non-standard HTTPS port.".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL is missing a host name.".to_string())?
        .to_ascii_lowercase();
    if !allowed_hosts
        .iter()
        .any(|allowed| host == allowed.to_ascii_lowercase())
    {
        return Err(format!("Host '{host}' is not in the update allowlist."));
    }
    if let Some(prefix) = required_prefix {
        let url_str = parsed.as_str();
        let matches_prefix = url_str
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix));
        let valid_boundary = prefix.ends_with('/')
            || url_str
                .as_bytes()
                .get(prefix.len())
                .map_or(true, |&b| matches!(b, b'/' | b'?' | b'#'));
        if !matches_prefix || !valid_boundary {
            return Err("URL path does not match the official repository prefix.".to_string());
        }
    }
    Ok(parsed)
}

pub fn parse_sha256sums(content: &str, expected_filename: &str) -> Option<String> {
    let target = expected_filename.trim();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let hash_part = parts.next()?.trim();
        let file_part = parts.next()?.trim().trim_start_matches('*');
        if hash_part.len() == 64
            && hash_part.bytes().all(|b| b.is_ascii_hexdigit())
            && file_part == target
        {
            return Some(hash_part.to_ascii_lowercase());
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedReleaseMetadata {
    etag: String,
    raw_json: String,
}

enum ApiMetadataResponse {
    Ok {
        bytes: Vec<u8>,
        etag: Option<String>,
    },
    NotModified,
    RateLimitedOrForbidden {
        status: u32,
        rate_limit_remaining: Option<u32>,
        rate_limit_reset_unix: Option<u64>,
        retry_after_secs: Option<u64>,
    },
}

fn sanitize_etag(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b == b'\r' || b == b'\n') {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ETAG_LEN {
        return None;
    }
    if trimmed.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn load_cached_release_metadata() -> Option<CachedReleaseMetadata> {
    let path = updates_cache_dir().ok()?.join(RELEASE_CACHE_FILENAME);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_METADATA_BYTES + 4096 {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    let mut cached: CachedReleaseMetadata = serde_json::from_str(&raw).ok()?;
    cached.etag = sanitize_etag(&cached.etag)?;
    Some(cached)
}

fn save_cached_release_metadata(etag: &str, raw_json: &str) {
    let Some(clean_etag) = sanitize_etag(etag) else {
        return;
    };
    let Ok(dir) = updates_cache_dir() else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let entry = CachedReleaseMetadata {
        etag: clean_etag,
        raw_json: raw_json.to_string(),
    };
    let Ok(serialized) = serde_json::to_string(&entry) else {
        return;
    };
    let final_path = dir.join(RELEASE_CACHE_FILENAME);
    let part_path = dir.join("latest-release-cache.part.json");
    if std::fs::write(&part_path, serialized).is_ok() {
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        if std::fs::rename(&part_path, &final_path).is_err() {
            let _ = std::fs::remove_file(&part_path);
        }
    }
}

fn parse_tag_from_release_page_url(raw_url: &str) -> Result<(String, Version, String), String> {
    let parsed = validate_https_url(
        raw_url,
        ALLOWED_RELEASE_PAGE_HOSTS,
        Some(GITHUB_RELEASE_PAGE_PREFIX),
    )?;
    let segments: Vec<&str> = parsed
        .path_segments()
        .ok_or_else(|| "Release redirect URL has no path segments.".to_string())?
        .collect();
    if segments.len() != 5
        || !segments[0].eq_ignore_ascii_case("edoflore")
        || !segments[1].eq_ignore_ascii_case("nexusmuxer")
        || !segments[2].eq_ignore_ascii_case("releases")
        || !segments[3].eq_ignore_ascii_case("tag")
    {
        return Err("Release redirect URL does not point to a valid release tag.".to_string());
    }
    let tag = segments[4];
    if tag.is_empty()
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return Err("Release tag contains unexpected characters.".to_string());
    }
    let remote_ver = parse_release_semver(tag)
        .ok_or_else(|| format!("Release tag '{tag}' is not a valid semantic version."))?;
    if !remote_ver.pre.is_empty() {
        return Err(format!("Ignoring prerelease tag '{tag}'."));
    }
    let html_url = format!("https://github.com/{}/{}/releases/tag/{tag}", segments[0], segments[1]);
    Ok((tag.to_string(), remote_ver, html_url))
}

fn build_fallback_release_info(
    tag_name: &str,
    remote_ver: &Version,
    html_url: &str,
    current_version: &Version,
    install_kind: InstallKind,
    checksums_text: Option<&str>,
) -> Result<Option<UpdateReleaseInfo>, String> {
    if !remote_ver.pre.is_empty() || remote_ver <= current_version {
        return Ok(None);
    }

    let valid_html_url = validate_https_url(
        html_url,
        ALLOWED_RELEASE_PAGE_HOSTS,
        Some(GITHUB_RELEASE_PAGE_PREFIX),
    )?;
    let asset_name = canonical_asset_filename(remote_ver, install_kind);
    let asset_url = validate_https_url(
        &format!("{GITHUB_ASSET_DOWNLOAD_PREFIX}{tag_name}/{asset_name}"),
        ALLOWED_DOWNLOAD_HOSTS,
        Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
    )?;
    let checksums_url = validate_https_url(
        &format!("{GITHUB_ASSET_DOWNLOAD_PREFIX}{tag_name}/{CHECKSUMS_FILENAME}"),
        ALLOWED_DOWNLOAD_HOSTS,
        Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
    )?;

    let can_auto_install = checksums_text
        .and_then(|txt| parse_sha256sums(txt, &asset_name))
        .is_some();

    let body = if can_auto_install {
        "Release notes could not be loaded because the GitHub API rate limit was reached. Click 'View on GitHub' to read the full changelog; automatic SHA-256 verified installation remains available.".to_string()
    } else {
        "Release notes could not be loaded because the GitHub API rate limit was reached. Click 'View on GitHub' to inspect and download this release.".to_string()
    };

    Ok(Some(UpdateReleaseInfo {
        version: remote_ver.to_string(),
        tag_name: tag_name.to_string(),
        release_name: format!("NexusMuxer v{remote_ver}"),
        body,
        published_at: None,
        html_url: valid_html_url.to_string(),
        install_kind,
        asset_name: Some(asset_name),
        asset_url: Some(asset_url.to_string()),
        asset_size: None,
        checksums_url: Some(checksums_url.to_string()),
        can_auto_install,
    }))
}

fn format_rate_limit_error(
    status: u32,
    rate_limit_remaining: Option<u32>,
    rate_limit_reset_unix: Option<u64>,
    retry_after_secs: Option<u64>,
    now_unix: u64,
    fallback_err: &str,
) -> String {
    if status == 429 || rate_limit_remaining == Some(0) {
        let wait_secs = retry_after_secs.or_else(|| {
            rate_limit_reset_unix.and_then(|reset| reset.checked_sub(now_unix))
        });
        let wait_hint = match wait_secs {
            Some(secs) => {
                let mins = ((secs + 59) / 60).max(1);
                format!(", retry in ~{mins} min")
            }
            None => String::new(),
        };
        format!(
            "GitHub API rate limit reached (HTTP {status}{wait_hint}) and web fallback failed ({fallback_err}). Please try again later."
        )
    } else {
        format!(
            "Update server returned HTTP status {status} and web fallback failed ({fallback_err})."
        )
    }
}

fn parse_github_release(
    raw_json: &str,
    current_version: &Version,
    install_kind: InstallKind,
) -> Result<Option<UpdateReleaseInfo>, String> {
    let rel: GithubRelease = serde_json::from_str(raw_json)
        .map_err(|e| format!("Failed to parse GitHub release metadata: {e}"))?;

    if rel.draft || rel.prerelease {
        return Ok(None);
    }

    let Some(remote_ver) = parse_release_semver(&rel.tag_name) else {
        return Ok(None);
    };
    if !remote_ver.pre.is_empty() || remote_ver <= *current_version {
        return Ok(None);
    }

    let html_url = validate_https_url(
        &rel.html_url,
        ALLOWED_RELEASE_PAGE_HOSTS,
        Some(GITHUB_RELEASE_PAGE_PREFIX),
    )?;

    let expected_asset = canonical_asset_filename(&remote_ver, install_kind);
    let mut matched_asset: Option<(String, String, u64)> = None;
    let mut checksums_url: Option<String> = None;

    for asset in &rel.assets {
        if asset.name == expected_asset {
            if asset.size > 0 && asset.size <= MAX_ASSET_BYTES {
                if let Ok(valid_url) = validate_https_url(
                    &asset.browser_download_url,
                    ALLOWED_DOWNLOAD_HOSTS,
                    Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
                ) {
                    matched_asset = Some((asset.name.clone(), valid_url.to_string(), asset.size));
                }
            }
        } else if asset.name == CHECKSUMS_FILENAME
            && asset.size > 0
            && asset.size <= MAX_CHECKSUMS_BYTES
        {
            if let Ok(valid_url) = validate_https_url(
                &asset.browser_download_url,
                ALLOWED_DOWNLOAD_HOSTS,
                Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
            ) {
                checksums_url = Some(valid_url.to_string());
            }
        }
    }

    let can_auto_install = matched_asset.is_some() && checksums_url.is_some();
    let (asset_name, asset_url, asset_size) = match matched_asset {
        Some((n, u, s)) => (Some(n), Some(u), Some(s)),
        None => (None, None, None),
    };

    Ok(Some(UpdateReleaseInfo {
        version: remote_ver.to_string(),
        tag_name: rel.tag_name,
        release_name: rel.name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            format!("NexusMuxer v{remote_ver}")
        }),
        body: rel.body.unwrap_or_default(),
        published_at: rel.published_at,
        html_url: html_url.to_string(),
        install_kind,
        asset_name,
        asset_url,
        asset_size,
        checksums_url,
        can_auto_install,
    }))
}

fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("Failed to open file for hashing: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to read file for hashing: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(bytes_to_lower_hex(&hasher.finalize()))
}

struct SpeedMeter {
    samples: VecDeque<(Duration, u64)>,
    smoothed_mib_s: Option<f64>,
}

impl SpeedMeter {
    fn new() -> Self {
        let mut samples = VecDeque::with_capacity(32);
        samples.push_back((Duration::ZERO, 0));
        Self {
            samples,
            smoothed_mib_s: None,
        }
    }

    fn record(&mut self, elapsed: Duration, total_bytes: u64) -> Option<f64> {
        if let Some(last) = self.samples.back_mut() {
            if last.0 == elapsed {
                last.1 = total_bytes;
            } else if elapsed > last.0 {
                self.samples.push_back((elapsed, total_bytes));
            }
        } else {
            self.samples.push_back((elapsed, total_bytes));
        }

        while self.samples.len() > 2
            && elapsed.saturating_sub(self.samples[1].0) >= SPEED_WINDOW
        {
            self.samples.pop_front();
        }

        let &(oldest_t, oldest_bytes) = self.samples.front()?;
        let dt = elapsed.saturating_sub(oldest_t).as_secs_f64();
        if dt < SPEED_WARMUP_SECS {
            return self.smoothed_mib_s;
        }

        let window_mib_s =
            (total_bytes.saturating_sub(oldest_bytes) as f64 / (1024.0 * 1024.0)) / dt;
        let next = match self.smoothed_mib_s {
            Some(prev) => prev * (1.0 - SPEED_EMA_ALPHA) + window_mib_s * SPEED_EMA_ALPHA,
            None => window_mib_s,
        };
        self.smoothed_mib_s = Some(next);
        Some(next)
    }
}

struct AsyncFileHashWriter {
    data_tx: Option<mpsc::SyncSender<(Vec<u8>, usize)>>,
    recycle_rx: mpsc::Receiver<Vec<u8>>,
    writer_handle: Option<std::thread::JoinHandle<Result<(u64, String), String>>>,
    part_path: PathBuf,
}

impl AsyncFileHashWriter {
    fn spawn(
        dest_part_path: &Path,
        preallocate_len: Option<u64>,
        cancel_flag: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        if let Some(parent) = dest_part_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create updates directory: {e}"))?;
        }

        let file = std::fs::File::create(dest_part_path)
            .map_err(|e| format!("Failed to create temporary download file: {e}"))?;
        if let Some(len) = preallocate_len.filter(|&l| l > 0) {
            let _ = file.set_len(len);
        }

        let (data_tx, data_rx) = mpsc::sync_channel::<(Vec<u8>, usize)>(DOWNLOAD_POOL_BUFFERS);
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(DOWNLOAD_POOL_BUFFERS);
        for _ in 0..DOWNLOAD_POOL_BUFFERS {
            let _ = recycle_tx.send(vec![0u8; DOWNLOAD_READ_CHUNK_BYTES]);
        }

        let handle = std::thread::Builder::new()
            .name("nexmux-update-writer".to_string())
            .spawn(move || -> Result<(u64, String), String> {
                let mut writer = BufWriter::with_capacity(DOWNLOAD_FILE_BUF_BYTES, file);
                let mut hasher = Sha256::new();
                let mut written_bytes: u64 = 0;

                while let Ok((buf, len)) = data_rx.recv() {
                    if cancel_flag.load(Ordering::SeqCst) {
                        drop(writer);
                        return Err("Update download cancelled by user.".to_string());
                    }
                    if len > 0 {
                        let slice = &buf[..len];
                        if let Err(e) = writer.write_all(slice) {
                            drop(writer);
                            return Err(format!("Failed to write temporary update file: {e}"));
                        }
                        hasher.update(slice);
                        written_bytes = written_bytes.saturating_add(len as u64);
                    }
                    let _ = recycle_tx.send(buf);
                }

                if cancel_flag.load(Ordering::SeqCst) {
                    drop(writer);
                    return Err("Update download cancelled by user.".to_string());
                }

                if let Err(e) = writer.flush() {
                    drop(writer);
                    return Err(format!("Failed to flush downloaded update file: {e}"));
                }
                let file = match writer.into_inner() {
                    Ok(f) => f,
                    Err(e) => {
                        return Err(format!("Failed to finalize buffered update writer: {e}"));
                    }
                };
                if preallocate_len.is_some_and(|expected| expected != written_bytes) {
                    let _ = file.set_len(written_bytes);
                }
                if let Err(e) = file.sync_all() {
                    drop(file);
                    return Err(format!("Failed to flush downloaded update file: {e}"));
                }
                drop(file);

                Ok((written_bytes, bytes_to_lower_hex(&hasher.finalize())))
            });

        let writer_handle = match handle {
            Ok(h) => h,
            Err(e) => {
                let _ = std::fs::remove_file(dest_part_path);
                return Err(format!("Failed to spawn update writer thread: {e}"));
            }
        };

        Ok(Self {
            data_tx: Some(data_tx),
            recycle_rx,
            writer_handle: Some(writer_handle),
            part_path: dest_part_path.to_path_buf(),
        })
    }

    fn acquire_buffer(&self, cancel_flag: &AtomicBool) -> Result<Vec<u8>, String> {
        loop {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err("Update download cancelled by user.".to_string());
            }
            match self.recycle_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(buf) => return Ok(buf),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Update writer thread stopped unexpectedly.".to_string());
                }
            }
        }
    }

    fn submit_buffer(&self, buf: Vec<u8>, len: usize) -> Result<(), String> {
        let tx = self
            .data_tx
            .as_ref()
            .ok_or_else(|| "Update writer channel is closed.".to_string())?;
        tx.send((buf, len))
            .map_err(|_| "Update writer thread stopped unexpectedly.".to_string())
    }

    fn abort_and_cleanup(mut self, err: String, cancel_flag: &AtomicBool) -> String {
        drop(self.data_tx.take());
        let writer_res = self.writer_handle.take().map(|h| h.join());
        let _ = std::fs::remove_file(&self.part_path);

        if cancel_flag.load(Ordering::SeqCst) {
            return "Update download cancelled by user.".to_string();
        }
        if err == "Update writer thread stopped unexpectedly."
            || err == "Update writer channel is closed."
        {
            if let Some(Ok(Err(writer_err))) = writer_res {
                return writer_err;
            }
        }
        err
    }

    fn finish(mut self, expected_len: Option<u64>) -> Result<(u64, String), String> {
        drop(self.data_tx.take());
        let handle = self
            .writer_handle
            .take()
            .ok_or_else(|| "Update writer handle is missing.".to_string())?;
        let res = match handle.join() {
            Ok(inner) => inner,
            Err(_) => {
                let _ = std::fs::remove_file(&self.part_path);
                return Err("Update writer thread panicked unexpectedly.".to_string());
            }
        };
        let (written_bytes, digest_hex) = match res {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&self.part_path);
                return Err(e);
            }
        };
        if let Some(exp) = expected_len {
            if written_bytes < exp {
                let _ = std::fs::remove_file(&self.part_path);
                return Err(format!(
                    "Incomplete update download: received {written_bytes} of {exp} bytes."
                ));
            }
        }
        Ok((written_bytes, digest_hex))
    }
}

impl Drop for AsyncFileHashWriter {
    fn drop(&mut self) {
        drop(self.data_tx.take());
        if let Some(handle) = self.writer_handle.take() {
            let _ = handle.join();
            let _ = std::fs::remove_file(&self.part_path);
        }
    }
}

fn emit_progress(app: &AppHandle, event: UpdateProgressEvent) {
    let _ = app.emit(UPDATE_PROGRESS_EVENT, event);
}

#[cfg(windows)]
mod win_imp {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        GetLastError, CERT_E_CHAINING, CERT_E_UNTRUSTEDROOT, ERROR_SUCCESS, TRUST_E_NOSIGNATURE,
    };
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
        WINHTTP_DISABLE_REDIRECTS, WINHTTP_ENABLE_SSL_REVOCATION, WINHTTP_FLAG_SECURE,
        WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        WINHTTP_HTTP2_RECEIVE_WINDOW, WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_OPTION_ENABLE_FEATURE, WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
        WINHTTP_OPTION_HTTP2_RECEIVE_WINDOW, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS,
        WINHTTP_PROTOCOL_FLAG_HTTP2, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CUSTOM,
        WINHTTP_QUERY_ETAG, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
        WINHTTP_QUERY_RETRY_AFTER, WINHTTP_QUERY_STATUS_CODE,
    };
    use windows_sys::Win32::Security::WinTrust::{
        WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
        WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_WHOLECHAIN,
        WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    struct WinHttpHandle(*mut c_void);

    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn to_wide_z(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn open_secure_session(receive_timeout_ms: i32) -> Result<WinHttpHandle, String> {
        let user_agent = format!("NexusMuxer/{}", env!("CARGO_PKG_VERSION"));
        let ua_w = to_wide_z(&user_agent);

        let raw = unsafe {
            WinHttpOpen(
                ua_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if raw.is_null() {
            let err = unsafe { GetLastError() };
            return Err(format!("WinHttpOpen failed (error {err})."));
        }
        let session = WinHttpHandle(raw);

        // Enforce TLS 1.2 / 1.3 only; fall back to TLS 1.2 on older Windows builds.
        let tls_both: u32 =
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
        let ok = unsafe {
            WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                (&tls_both as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if ok == 0 {
            let tls_12: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
            let ok12 = unsafe {
                WinHttpSetOption(
                    session.0,
                    WINHTTP_OPTION_SECURE_PROTOCOLS,
                    (&tls_12 as *const u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                )
            };
            if ok12 == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to enforce TLS 1.2+ (error {err})."));
            }
        }

        // Disable automatic redirects at session level so every hop is allowlist-verified.
        let redirect_never: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        unsafe {
            WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&redirect_never as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
            // Best-effort HTTP/2 with a larger stream receive window; older OS builds fall back to HTTP/1.1.
            let enable_http2: u32 = WINHTTP_PROTOCOL_FLAG_HTTP2;
            let _ = WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
                (&enable_http2 as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
            let h2_win = WINHTTP_HTTP2_RECEIVE_WINDOW {
                ulStreamWindow: 4 * 1024 * 1024,
                ulStreamWindowUpdateDelta: 2 * 1024 * 1024,
            };
            let _ = WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_HTTP2_RECEIVE_WINDOW,
                (&h2_win as *const WINHTTP_HTTP2_RECEIVE_WINDOW).cast::<c_void>(),
                std::mem::size_of::<WINHTTP_HTTP2_RECEIVE_WINDOW>() as u32,
            );
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, receive_timeout_ms);
        }

        Ok(session)
    }

    fn query_status_code(request: *mut c_void) -> Result<u32, String> {
        let mut status: u32 = 0;
        let mut len: u32 = std::mem::size_of::<u32>() as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status as *mut u32).cast::<c_void>(),
                &mut len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("Failed to read HTTP status code (error {err})."));
        }
        Ok(status)
    }

    fn query_content_length(request: *mut c_void) -> Option<u64> {
        let mut buf = vec![0u16; 64];
        let mut byte_len: u32 = (buf.len() * 2) as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_CONTENT_LENGTH,
                std::ptr::null(),
                buf.as_mut_ptr().cast::<c_void>(),
                &mut byte_len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || byte_len == 0 {
            return None;
        }
        let u16_len = (byte_len as usize) / 2;
        let s = String::from_utf16_lossy(&buf[..u16_len]);
        s.trim().trim_end_matches('\0').parse::<u64>().ok()
    }

    fn query_location_header(request: *mut c_void) -> Result<String, String> {
        let mut byte_len: u32 = 0;
        unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_LOCATION,
                std::ptr::null(),
                std::ptr::null_mut(),
                &mut byte_len,
                std::ptr::null_mut(),
            );
        }
        if byte_len == 0 || byte_len > 16 * 1024 {
            return Err("Redirect response is missing a valid Location header.".to_string());
        }
        let mut buf = vec![0u16; (byte_len as usize + 1) / 2 + 1];
        let mut actual_len = (buf.len() * 2) as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_LOCATION,
                std::ptr::null(),
                buf.as_mut_ptr().cast::<c_void>(),
                &mut actual_len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("Failed to read redirect Location header (error {err})."));
        }
        let u16_len = (actual_len as usize) / 2;
        let loc = String::from_utf16_lossy(&buf[..u16_len])
            .trim()
            .trim_end_matches('\0')
            .to_string();
        if loc.is_empty() {
            return Err("Redirect response contained an empty Location header.".to_string());
        }
        Ok(loc)
    }

    fn query_header_string(
        request: *mut c_void,
        info_level: u32,
        custom_name: Option<&str>,
    ) -> Option<String> {
        let name_w = custom_name.map(to_wide_z);
        let name_ptr = name_w
            .as_ref()
            .map_or(std::ptr::null(), |w| w.as_ptr());
        let mut byte_len: u32 = 0;
        unsafe {
            WinHttpQueryHeaders(
                request,
                info_level,
                name_ptr,
                std::ptr::null_mut(),
                &mut byte_len,
                std::ptr::null_mut(),
            );
        }
        if byte_len == 0 || byte_len > 4096 {
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize + 1) / 2 + 1];
        let mut actual_len = (buf.len() * 2) as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                info_level,
                name_ptr,
                buf.as_mut_ptr().cast::<c_void>(),
                &mut actual_len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || actual_len == 0 {
            return None;
        }
        let u16_len = (actual_len as usize) / 2;
        let val = String::from_utf16_lossy(&buf[..u16_len])
            .trim()
            .trim_end_matches('\0')
            .to_string();
        if val.is_empty() {
            None
        } else {
            Some(val)
        }
    }

    fn read_response_bytes(
        req: *mut c_void,
        content_len: Option<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, String> {
        if let Some(len) = content_len {
            if len > max_bytes {
                return Err(format!(
                    "Server response exceeds maximum allowed size ({max_bytes} bytes)."
                ));
            }
        }
        let mut data = Vec::with_capacity(content_len.unwrap_or(8192).min(max_bytes) as usize);
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let mut bytes_read: u32 = 0;
            let ok = unsafe {
                WinHttpReadData(
                    req,
                    chunk.as_mut_ptr().cast::<c_void>(),
                    chunk.len() as u32,
                    &mut bytes_read,
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to read HTTPS response body (error {err})."));
            }
            if bytes_read == 0 {
                break;
            }
            if data.len() as u64 + bytes_read as u64 > max_bytes {
                return Err(format!(
                    "Server response exceeds maximum allowed size ({max_bytes} bytes)."
                ));
            }
            data.extend_from_slice(&chunk[..bytes_read as usize]);
        }
        Ok(data)
    }

    pub fn winhttp_get_github_api_metadata(
        if_none_match: Option<&str>,
    ) -> Result<ApiMetadataResponse, String> {
        let mut current = validate_https_url(
            GITHUB_LATEST_RELEASE_URL,
            ALLOWED_API_HOSTS,
            Some(GITHUB_LATEST_RELEASE_URL),
        )?;
        let session = open_secure_session(15_000)?;
        let clean_etag = if_none_match.and_then(sanitize_etag);

        for hop in 0..=MAX_REDIRECTS {
            let host = current
                .host_str()
                .ok_or_else(|| "URL is missing a host name.".to_string())?
                .to_string();
            let port = current.port_or_known_default().unwrap_or(443);
            let object_name = match current.query() {
                Some(q) => format!("{}?{q}", current.path()),
                None => current.path().to_string(),
            };

            let host_w = to_wide_z(&host);
            let raw_conn = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
            if raw_conn.is_null() {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to connect to '{host}' (error {err})."));
            }
            let conn = WinHttpHandle(raw_conn);

            let verb_w = to_wide_z("GET");
            let obj_w = to_wide_z(&object_name);
            let raw_req = unsafe {
                WinHttpOpenRequest(
                    conn.0,
                    verb_w.as_ptr(),
                    obj_w.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            };
            if raw_req.is_null() {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to create HTTPS request (error {err})."));
            }
            let req = WinHttpHandle(raw_req);

            let disable_redirects: u32 = WINHTTP_DISABLE_REDIRECTS;
            let enable_revocation: u32 = WINHTTP_ENABLE_SSL_REVOCATION;
            unsafe {
                WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&disable_redirects as *const u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
                WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_ENABLE_FEATURE,
                    (&enable_revocation as *const u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
            }

            if host.eq_ignore_ascii_case("api.github.com") {
                let mut hdrs = String::from(
                    "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
                );
                if let Some(etag) = clean_etag.as_deref() {
                    hdrs.push_str(&format!("If-None-Match: {etag}\r\n"));
                }
                let headers_w = to_wide_z(&hdrs);
                unsafe {
                    WinHttpAddRequestHeaders(
                        req.0,
                        headers_w.as_ptr(),
                        u32::MAX,
                        WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                    );
                }
            }

            let sent = unsafe {
                WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0)
            };
            if sent == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("HTTPS request failed (error {err})."));
            }

            let received = unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) };
            if received == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to receive HTTPS response (error {err})."));
            }

            let status = query_status_code(req.0)?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop >= MAX_REDIRECTS {
                    return Err("Too many HTTP redirects while contacting update server.".to_string());
                }
                let loc = query_location_header(req.0)?;
                let joined = current
                    .join(&loc)
                    .map_err(|e| format!("Invalid redirect Location URL: {e}"))?;
                current = validate_https_url(joined.as_str(), ALLOWED_API_HOSTS, None)?;
                continue;
            }

            if status == 304 {
                return Ok(ApiMetadataResponse::NotModified);
            }

            if matches!(status, 403 | 429) {
                let rate_limit_remaining =
                    query_header_string(req.0, WINHTTP_QUERY_CUSTOM, Some("X-RateLimit-Remaining"))
                        .and_then(|s| s.parse::<u32>().ok());
                let rate_limit_reset_unix =
                    query_header_string(req.0, WINHTTP_QUERY_CUSTOM, Some("X-RateLimit-Reset"))
                        .and_then(|s| s.parse::<u64>().ok());
                let retry_after_secs =
                    query_header_string(req.0, WINHTTP_QUERY_RETRY_AFTER, None)
                        .and_then(|s| s.parse::<u64>().ok());
                return Ok(ApiMetadataResponse::RateLimitedOrForbidden {
                    status,
                    rate_limit_remaining,
                    rate_limit_reset_unix,
                    retry_after_secs,
                });
            }

            if !(200..300).contains(&status) {
                return Err(format!("Update server returned HTTP status {status}."));
            }

            let etag = query_header_string(req.0, WINHTTP_QUERY_ETAG, None)
                .and_then(|s| sanitize_etag(&s));
            let content_len = query_content_length(req.0);
            let bytes = read_response_bytes(req.0, content_len, MAX_METADATA_BYTES)?;
            return Ok(ApiMetadataResponse::Ok { bytes, etag });
        }

        Err("Too many HTTP redirects while contacting update server.".to_string())
    }

    pub fn winhttp_resolve_latest_release_redirect() -> Result<String, String> {
        let mut current = validate_https_url(
            GITHUB_LATEST_RELEASE_WEB_URL,
            ALLOWED_RELEASE_PAGE_HOSTS,
            Some(GITHUB_RELEASE_PAGE_PREFIX),
        )?;
        let session = open_secure_session(15_000)?;

        for hop in 0..=MAX_REDIRECTS {
            let host = current
                .host_str()
                .ok_or_else(|| "URL is missing a host name.".to_string())?
                .to_string();
            let port = current.port_or_known_default().unwrap_or(443);
            let object_name = match current.query() {
                Some(q) => format!("{}?{q}", current.path()),
                None => current.path().to_string(),
            };

            let host_w = to_wide_z(&host);
            let raw_conn = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
            if raw_conn.is_null() {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to connect to '{host}' (error {err})."));
            }
            let conn = WinHttpHandle(raw_conn);

            let verb_w = to_wide_z("GET");
            let obj_w = to_wide_z(&object_name);
            let raw_req = unsafe {
                WinHttpOpenRequest(
                    conn.0,
                    verb_w.as_ptr(),
                    obj_w.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            };
            if raw_req.is_null() {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to create HTTPS request (error {err})."));
            }
            let req = WinHttpHandle(raw_req);

            let disable_redirects: u32 = WINHTTP_DISABLE_REDIRECTS;
            let enable_revocation: u32 = WINHTTP_ENABLE_SSL_REVOCATION;
            unsafe {
                WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&disable_redirects as *const u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
                WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_ENABLE_FEATURE,
                    (&enable_revocation as *const u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
            }

            let sent = unsafe {
                WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0)
            };
            if sent == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("HTTPS request failed (error {err})."));
            }

            let received = unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) };
            if received == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to receive HTTPS response (error {err})."));
            }

            let status = query_status_code(req.0)?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop >= MAX_REDIRECTS {
                    return Err("Too many HTTP redirects on release page fallback.".to_string());
                }
                let loc = query_location_header(req.0)?;
                let joined = current
                    .join(&loc)
                    .map_err(|e| format!("Invalid redirect Location URL: {e}"))?;
                let validated = validate_https_url(
                    joined.as_str(),
                    ALLOWED_RELEASE_PAGE_HOSTS,
                    Some(GITHUB_RELEASE_PAGE_PREFIX),
                )?;
                if parse_tag_from_release_page_url(validated.as_str()).is_ok() {
                    return Ok(validated.to_string());
                }
                current = validated;
                continue;
            }

            return Err(format!(
                "Expected redirect from GitHub releases/latest, got HTTP {status}."
            ));
        }

        Err("Too many HTTP redirects on release page fallback.".to_string())
    }

    /// Executes an HTTPS GET request following up to `MAX_REDIRECTS` redirects,
    /// validating every hop against `allowed_hosts` and returning the open handles.
    fn open_verified_get_stream(
        initial_url: &str,
        allowed_hosts: &[&str],
        initial_required_prefix: Option<&str>,
        receive_timeout_ms: i32,
    ) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, Option<u64>), String> {
        let mut current = validate_https_url(initial_url, allowed_hosts, initial_required_prefix)?;
        let session = open_secure_session(receive_timeout_ms)?;

        for hop in 0..=MAX_REDIRECTS {
            let host = current
                .host_str()
                .ok_or_else(|| "URL is missing a host name.".to_string())?
                .to_string();
            let port = current.port_or_known_default().unwrap_or(443);
            let object_name = match current.query() {
                Some(q) => format!("{}?{q}", current.path()),
                None => current.path().to_string(),
            };

            let host_w = to_wide_z(&host);
            let raw_conn = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
            if raw_conn.is_null() {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to connect to '{host}' (error {err})."));
            }
            let conn = WinHttpHandle(raw_conn);

            let verb_w = to_wide_z("GET");
            let obj_w = to_wide_z(&object_name);
            let raw_req = unsafe {
                WinHttpOpenRequest(
                    conn.0,
                    verb_w.as_ptr(),
                    obj_w.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            };
            if raw_req.is_null() {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to create HTTPS request (error {err})."));
            }
            let req = WinHttpHandle(raw_req);

            let disable_redirects: u32 = WINHTTP_DISABLE_REDIRECTS;
            let enable_revocation: u32 = WINHTTP_ENABLE_SSL_REVOCATION;
            unsafe {
                WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&disable_redirects as *const u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
                WinHttpSetOption(
                    req.0,
                    WINHTTP_OPTION_ENABLE_FEATURE,
                    (&enable_revocation as *const u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                );
            }

            // Send GitHub REST API headers strictly to api.github.com, never to redirected CDN hosts.
            if host.eq_ignore_ascii_case("api.github.com") {
                let headers_w =
                    to_wide_z("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n");
                unsafe {
                    WinHttpAddRequestHeaders(
                        req.0,
                        headers_w.as_ptr(),
                        u32::MAX,
                        WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                    );
                }
            }

            let sent = unsafe {
                WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0)
            };
            if sent == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("HTTPS request failed (error {err})."));
            }

            let received = unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) };
            if received == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!("Failed to receive HTTPS response (error {err})."));
            }

            let status = query_status_code(req.0)?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop >= MAX_REDIRECTS {
                    return Err("Too many HTTP redirects while contacting update server.".to_string());
                }
                let loc = query_location_header(req.0)?;
                let joined = current
                    .join(&loc)
                    .map_err(|e| format!("Invalid redirect Location URL: {e}"))?;
                current = validate_https_url(joined.as_str(), allowed_hosts, None)?;
                continue;
            }

            if !(200..300).contains(&status) {
                return Err(format!("Update server returned HTTP status {status}."));
            }

            let content_len = query_content_length(req.0);
            return Ok((session, conn, req, content_len));
        }

        Err("Too many HTTP redirects while contacting update server.".to_string())
    }

    pub fn winhttp_get_bytes(
        url: &str,
        allowed_hosts: &[&str],
        initial_required_prefix: Option<&str>,
        max_bytes: u64,
        receive_timeout_ms: i32,
    ) -> Result<Vec<u8>, String> {
        let (_session, _conn, req, content_len) = open_verified_get_stream(
            url,
            allowed_hosts,
            initial_required_prefix,
            receive_timeout_ms,
        )?;
        read_response_bytes(req.0, content_len, max_bytes)
    }

    pub fn winhttp_download_to_file<F>(
        url: &str,
        allowed_hosts: &[&str],
        initial_required_prefix: Option<&str>,
        dest_part_path: &Path,
        max_bytes: u64,
        cancel_flag: &Arc<AtomicBool>,
        mut on_progress: F,
    ) -> Result<(u64, String), String>
    where
        F: FnMut(u64, Option<u64>, Option<f64>),
    {
        let (_session, _conn, req, content_len) =
            open_verified_get_stream(url, allowed_hosts, initial_required_prefix, 60_000)?;
        if let Some(len) = content_len {
            if len > max_bytes {
                return Err(format!("Update asset exceeds maximum allowed size ({max_bytes} bytes)."));
            }
        }

        let preallocate_len = content_len.filter(|&len| len > 0 && len <= max_bytes);
        let writer =
            AsyncFileHashWriter::spawn(dest_part_path, preallocate_len, Arc::clone(cancel_flag))?;

        let mut buf = match writer.acquire_buffer(cancel_flag.as_ref()) {
            Ok(b) => b,
            Err(e) => return Err(writer.abort_and_cleanup(e, cancel_flag.as_ref())),
        };
        let mut filled: usize = 0;
        let mut total_downloaded: u64 = 0;
        let started = Instant::now();
        let mut last_emit = started;
        let mut last_flush = started;
        let mut speed_meter = SpeedMeter::new();

        loop {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err(writer.abort_and_cleanup(
                    "Update download cancelled by user.".to_string(),
                    cancel_flag.as_ref(),
                ));
            }

            let mut bytes_read: u32 = 0;
            let avail = buf.len() - filled;
            let ok = unsafe {
                WinHttpReadData(
                    req.0,
                    buf[filled..].as_mut_ptr().cast::<c_void>(),
                    avail as u32,
                    &mut bytes_read,
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                return Err(writer.abort_and_cleanup(
                    format!("Failed while downloading update asset (error {err})."),
                    cancel_flag.as_ref(),
                ));
            }
            if bytes_read == 0 {
                break;
            }

            let n = bytes_read as usize;
            filled += n;
            total_downloaded = total_downloaded.saturating_add(n as u64);
            if total_downloaded > max_bytes {
                return Err(writer.abort_and_cleanup(
                    "Update asset exceeded maximum allowed download size.".to_string(),
                    cancel_flag.as_ref(),
                ));
            }

            if filled >= buf.len()
                || (filled > 0 && last_flush.elapsed() >= Duration::from_millis(100))
            {
                if let Err(e) = writer.submit_buffer(buf, filled) {
                    return Err(writer.abort_and_cleanup(e, cancel_flag.as_ref()));
                }
                buf = match writer.acquire_buffer(cancel_flag.as_ref()) {
                    Ok(b) => b,
                    Err(e) => return Err(writer.abort_and_cleanup(e, cancel_flag.as_ref())),
                };
                filled = 0;
                last_flush = Instant::now();
            }

            if last_emit.elapsed() >= Duration::from_millis(100) {
                let speed = speed_meter.record(started.elapsed(), total_downloaded);
                on_progress(total_downloaded, content_len, speed);
                last_emit = Instant::now();
            }
        }

        if filled > 0 {
            if let Err(e) = writer.submit_buffer(buf, filled) {
                return Err(writer.abort_and_cleanup(e, cancel_flag.as_ref()));
            }
        }

        writer.finish(content_len)
    }

    pub fn verify_authenticode(path: &Path) -> Result<AuthenticodeStatus, String> {
        let wide_path = to_wide_z(&path.to_string_lossy());
        let mut file_info = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: wide_path.as_ptr(),
            hFile: std::ptr::null_mut(),
            pgKnownSubject: std::ptr::null_mut(),
        };

        let mut data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            pPolicyCallbackData: std::ptr::null_mut(),
            pSIPClientData: std::ptr::null_mut(),
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: &mut file_info,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            hWVTStateData: std::ptr::null_mut(),
            pwszURLReference: std::ptr::null_mut(),
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
            dwUIContext: 0,
            pSignatureSettings: std::ptr::null_mut(),
        };

        let mut action_guid = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let status = unsafe {
            WinVerifyTrust(
                std::ptr::null_mut(),
                &mut action_guid,
                (&mut data as *mut WINTRUST_DATA).cast::<c_void>(),
            )
        };

        // Always release the WinVerifyTrust state handle.
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        unsafe {
            WinVerifyTrust(
                std::ptr::null_mut(),
                &mut action_guid,
                (&mut data as *mut WINTRUST_DATA).cast::<c_void>(),
            );
        }

        if status == ERROR_SUCCESS as i32 {
            Ok(AuthenticodeStatus::Trusted)
        } else if status == CERT_E_UNTRUSTEDROOT || status == CERT_E_CHAINING {
            Ok(AuthenticodeStatus::SelfSigned)
        } else if status == TRUST_E_NOSIGNATURE {
            Ok(AuthenticodeStatus::Unsigned)
        } else {
            Err(format!(
                "Authenticode signature verification failed (status 0x{:08X}).",
                status as u32
            ))
        }
    }

    pub fn shell_open_verified_target(target: &str) -> Result<(), String> {
        let op_w = to_wide_z("open");
        let target_w = to_wide_z(target);
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op_w.as_ptr(),
                target_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (rc as isize) <= 32 {
            return Err(format!(
                "Windows ShellExecuteW failed to open target (code {}).",
                rc as isize
            ));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod win_imp {
    use super::*;

    pub fn winhttp_get_github_api_metadata(
        _if_none_match: Option<&str>,
    ) -> Result<ApiMetadataResponse, String> {
        Err("Native HTTPS update checks are only supported on Windows.".to_string())
    }

    pub fn winhttp_resolve_latest_release_redirect() -> Result<String, String> {
        Err("Native HTTPS update checks are only supported on Windows.".to_string())
    }

    pub fn winhttp_get_bytes(
        _url: &str,
        _allowed_hosts: &[&str],
        _initial_required_prefix: Option<&str>,
        _max_bytes: u64,
        _receive_timeout_ms: i32,
    ) -> Result<Vec<u8>, String> {
        Err("Native HTTPS update checks are only supported on Windows.".to_string())
    }

    pub fn winhttp_download_to_file<F>(
        _url: &str,
        _allowed_hosts: &[&str],
        _initial_required_prefix: Option<&str>,
        _dest_part_path: &Path,
        _max_bytes: u64,
        _cancel_flag: &Arc<AtomicBool>,
        _on_progress: F,
    ) -> Result<(u64, String), String>
    where
        F: FnMut(u64, Option<u64>, Option<f64>),
    {
        Err("Native HTTPS update downloads are only supported on Windows.".to_string())
    }

    pub fn verify_authenticode(_path: &Path) -> Result<AuthenticodeStatus, String> {
        Ok(AuthenticodeStatus::NotApplicable)
    }

    pub fn shell_open_verified_target(_target: &str) -> Result<(), String> {
        Err("Shell open is only supported on Windows.".to_string())
    }
}

fn check_for_updates_via_web_fallback(
    current: &Version,
    install_kind: InstallKind,
) -> Result<Option<UpdateReleaseInfo>, String> {
    let tag_url = win_imp::winhttp_resolve_latest_release_redirect()?;
    let (tag_name, remote_ver, html_url) = parse_tag_from_release_page_url(&tag_url)?;
    if remote_ver <= *current {
        return Ok(None);
    }
    let checksums_url = format!("{GITHUB_ASSET_DOWNLOAD_PREFIX}{tag_name}/{CHECKSUMS_FILENAME}");
    let checksums_bytes = win_imp::winhttp_get_bytes(
        &checksums_url,
        ALLOWED_DOWNLOAD_HOSTS,
        Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
        MAX_CHECKSUMS_BYTES,
        15_000,
    )
    .ok();
    let checksums_text = checksums_bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok());
    build_fallback_release_info(
        &tag_name,
        &remote_ver,
        &html_url,
        current,
        install_kind,
        checksums_text,
    )
}

fn current_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn check_for_updates(
    manual: bool,
    auto_enabled: bool,
    skipped_version: Option<String>,
) -> Result<UpdateCheckResult, String> {
    let current = current_app_version();
    let install_kind = detect_install_kind();

    // Strict gating: never touch WinHTTP when automatic checks are disabled.
    if !manual && !auto_enabled {
        return Ok(UpdateCheckResult {
            status: "disabled",
            current_version: current.to_string(),
            install_kind,
            release: None,
            skipped: false,
        });
    }

    let cached = load_cached_release_metadata();
    let initial_resp =
        win_imp::winhttp_get_github_api_metadata(cached.as_ref().map(|c| c.etag.as_str()))?;

    let maybe_release = match initial_resp {
        ApiMetadataResponse::Ok { bytes, etag } => {
            let raw_json = std::str::from_utf8(&bytes)
                .map_err(|e| format!("GitHub release metadata is not valid UTF-8: {e}"))?;
            let parsed = parse_github_release(raw_json, &current, install_kind)?;
            if let Some(tag) = etag.as_deref() {
                save_cached_release_metadata(tag, raw_json);
            }
            parsed
        }
        ApiMetadataResponse::NotModified => {
            if let Some(ref c) = cached {
                match parse_github_release(&c.raw_json, &current, install_kind) {
                    Ok(parsed) => parsed,
                    Err(_) => match win_imp::winhttp_get_github_api_metadata(None)? {
                        ApiMetadataResponse::Ok { bytes, etag } => {
                            let raw_json = std::str::from_utf8(&bytes).map_err(|e| {
                                format!("GitHub release metadata is not valid UTF-8: {e}")
                            })?;
                            let parsed = parse_github_release(raw_json, &current, install_kind)?;
                            if let Some(tag) = etag.as_deref() {
                                save_cached_release_metadata(tag, raw_json);
                            }
                            parsed
                        }
                        ApiMetadataResponse::RateLimitedOrForbidden {
                            status,
                            rate_limit_remaining,
                            rate_limit_reset_unix,
                            retry_after_secs,
                        } => check_for_updates_via_web_fallback(&current, install_kind).map_err(
                            |fallback_err| {
                                format_rate_limit_error(
                                    status,
                                    rate_limit_remaining,
                                    rate_limit_reset_unix,
                                    retry_after_secs,
                                    current_unix_seconds(),
                                    &fallback_err,
                                )
                            },
                        )?,
                        ApiMetadataResponse::NotModified => None,
                    },
                }
            } else {
                match win_imp::winhttp_get_github_api_metadata(None)? {
                    ApiMetadataResponse::Ok { bytes, etag } => {
                        let raw_json = std::str::from_utf8(&bytes).map_err(|e| {
                            format!("GitHub release metadata is not valid UTF-8: {e}")
                        })?;
                        let parsed = parse_github_release(raw_json, &current, install_kind)?;
                        if let Some(tag) = etag.as_deref() {
                            save_cached_release_metadata(tag, raw_json);
                        }
                        parsed
                    }
                    ApiMetadataResponse::RateLimitedOrForbidden {
                        status,
                        rate_limit_remaining,
                        rate_limit_reset_unix,
                        retry_after_secs,
                    } => check_for_updates_via_web_fallback(&current, install_kind).map_err(
                        |fallback_err| {
                            format_rate_limit_error(
                                status,
                                rate_limit_remaining,
                                rate_limit_reset_unix,
                                retry_after_secs,
                                current_unix_seconds(),
                                &fallback_err,
                            )
                        },
                    )?,
                    ApiMetadataResponse::NotModified => None,
                }
            }
        }
        ApiMetadataResponse::RateLimitedOrForbidden {
            status,
            rate_limit_remaining,
            rate_limit_reset_unix,
            retry_after_secs,
        } => check_for_updates_via_web_fallback(&current, install_kind).map_err(
            |fallback_err| {
                format_rate_limit_error(
                    status,
                    rate_limit_remaining,
                    rate_limit_reset_unix,
                    retry_after_secs,
                    current_unix_seconds(),
                    &fallback_err,
                )
            },
        )?,
    };

    let Some(release) = maybe_release else {
        return Ok(UpdateCheckResult {
            status: "up_to_date",
            current_version: current.to_string(),
            install_kind,
            release: None,
            skipped: false,
        });
    };

    let skipped = skipped_version
        .as_deref()
        .map(|s| s.trim().trim_start_matches('v').trim_start_matches('V'))
        .is_some_and(|s| !s.is_empty() && s == release.version);

    Ok(UpdateCheckResult {
        status: "update_available",
        current_version: current.to_string(),
        install_kind,
        release: Some(release),
        skipped,
    })
}

pub fn download_and_install_update(
    app: &AppHandle,
    state: &UpdaterState,
    release: UpdateReleaseInfo,
) -> Result<UpdateInstallResult, String> {
    if state
        .in_progress
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("An update download is already in progress.".to_string());
    }
    state.cancel_flag.store(false, Ordering::SeqCst);
    let _guard = InProgressGuard {
        flag: Arc::clone(&state.in_progress),
    };

    let current = current_app_version();
    let target_ver = parse_release_semver(&release.version)
        .ok_or_else(|| "Invalid target release version.".to_string())?;
    if !target_ver.pre.is_empty() || target_ver <= current {
        return Err("Target release version is not newer than the installed version.".to_string());
    }

    let install_kind = detect_install_kind();
    let canonical_name = canonical_asset_filename(&target_ver, install_kind);

    let checksums_url_raw = release
        .checksums_url
        .as_deref()
        .ok_or_else(|| "Release is missing SHA256SUMS.txt; automatic installation refused.".to_string())?;
    let asset_url_raw = release
        .asset_url
        .as_deref()
        .ok_or_else(|| format!("Release is missing expected asset '{canonical_name}'."))?;

    let checksums_url = validate_https_url(
        checksums_url_raw,
        ALLOWED_DOWNLOAD_HOSTS,
        Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
    )?;
    let asset_url = validate_https_url(
        asset_url_raw,
        ALLOWED_DOWNLOAD_HOSTS,
        Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
    )?;

    emit_progress(
        app,
        UpdateProgressEvent {
            stage: "fetching_checksums",
            downloaded_bytes: 0,
            total_bytes: None,
            percent: None,
            speed_mb_s: None,
        },
    );

    let checksum_bytes = win_imp::winhttp_get_bytes(
        checksums_url.as_str(),
        ALLOWED_DOWNLOAD_HOSTS,
        Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
        MAX_CHECKSUMS_BYTES,
        20_000,
    )?;
    let checksum_text = std::str::from_utf8(&checksum_bytes)
        .map_err(|e| format!("SHA256SUMS.txt is not valid UTF-8: {e}"))?;
    let expected_sha256 = parse_sha256sums(checksum_text, &canonical_name).ok_or_else(|| {
        format!(
            "SHA256SUMS.txt does not contain a valid SHA-256 entry for '{canonical_name}'."
        )
    })?;

    let cache_dir = updates_cache_dir()?;
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("Failed to create updates cache directory: {e}"))?;
    let final_path = cache_dir.join(&canonical_name);
    let part_path = cache_dir.join(format!("{canonical_name}.part"));

    let mut need_download = true;
    if final_path.is_file() {
        if let Ok(existing_hash) = compute_file_sha256(&final_path) {
            if constant_time_eq(existing_hash.as_bytes(), expected_sha256.as_bytes()) {
                need_download = false;
            }
        }
        if need_download {
            let _ = std::fs::remove_file(&final_path);
        }
    }

    if need_download {
        let required_bytes = release
            .asset_size
            .unwrap_or(150 * 1024 * 1024)
            .min(MAX_ASSET_BYTES)
            .saturating_add(MIN_FREE_DISK_MARGIN_BYTES);
        if let Ok(free_bytes) = nexusmuxer_win32::free_disk_space_bytes(&cache_dir) {
            if free_bytes < required_bytes {
                return Err(format!(
                    "Insufficient free disk space to download update ({} MB available, {} MB required).",
                    free_bytes / (1024 * 1024),
                    required_bytes / (1024 * 1024)
                ));
            }
        }

        let _ = std::fs::remove_file(&part_path);
        let app_for_cb = app.clone();
        let download_res = win_imp::winhttp_download_to_file(
            asset_url.as_str(),
            ALLOWED_DOWNLOAD_HOSTS,
            Some(GITHUB_ASSET_DOWNLOAD_PREFIX),
            &part_path,
            MAX_ASSET_BYTES,
            &state.cancel_flag,
            |downloaded, total, speed| {
                let pct = total
                    .filter(|&t| t > 0)
                    .map(|t| ((downloaded as f64 / t as f64) * 100.0).clamp(0.0, 100.0));
                emit_progress(
                    &app_for_cb,
                    UpdateProgressEvent {
                        stage: "downloading",
                        downloaded_bytes: downloaded,
                        total_bytes: total,
                        percent: pct,
                        speed_mb_s: speed,
                    },
                );
            },
        );

        let (downloaded_bytes, actual_sha256) = match download_res {
            Ok(v) => v,
            Err(e) => {
                if state.cancel_flag.load(Ordering::SeqCst) {
                    emit_progress(
                        app,
                        UpdateProgressEvent {
                            stage: "cancelled",
                            downloaded_bytes: 0,
                            total_bytes: None,
                            percent: None,
                            speed_mb_s: None,
                        },
                    );
                }
                return Err(e);
            }
        };

        emit_progress(
            app,
            UpdateProgressEvent {
                stage: "verifying",
                downloaded_bytes,
                total_bytes: Some(downloaded_bytes),
                percent: Some(100.0),
                speed_mb_s: None,
            },
        );

        if !constant_time_eq(actual_sha256.as_bytes(), expected_sha256.as_bytes()) {
            let _ = std::fs::remove_file(&part_path);
            return Err("SHA-256 verification failed: downloaded file does not match SHA256SUMS.txt.".to_string());
        }

        if install_kind == InstallKind::Installed {
            if let Err(e) = win_imp::verify_authenticode(&part_path) {
                let _ = std::fs::remove_file(&part_path);
                return Err(e);
            }
        }

        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        if let Err(e) = std::fs::rename(&part_path, &final_path) {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("Failed to finalize downloaded update file: {e}"));
        }
    } else {
        emit_progress(
            app,
            UpdateProgressEvent {
                stage: "verifying",
                downloaded_bytes: 0,
                total_bytes: None,
                percent: Some(100.0),
                speed_mb_s: None,
            },
        );
    }

    // TOCTOU protection: re-verify hash (and Authenticode for executables) immediately before use.
    let final_sha256 = compute_file_sha256(&final_path)?;
    if !constant_time_eq(final_sha256.as_bytes(), expected_sha256.as_bytes()) {
        let _ = std::fs::remove_file(&final_path);
        return Err("SHA-256 re-verification failed before launch.".to_string());
    }

    let authenticode_status = if install_kind == InstallKind::Installed {
        match win_imp::verify_authenticode(&final_path) {
            Ok(st) => st,
            Err(e) => {
                let _ = std::fs::remove_file(&final_path);
                return Err(e);
            }
        }
    } else {
        AuthenticodeStatus::NotApplicable
    };

    if install_kind == InstallKind::Installed {
        emit_progress(
            app,
            UpdateProgressEvent {
                stage: "launching",
                downloaded_bytes: 0,
                total_bytes: None,
                percent: Some(100.0),
                speed_mb_s: None,
            },
        );
        win_imp::shell_open_verified_target(&final_path.to_string_lossy())?;
        Ok(UpdateInstallResult {
            launched_installer: true,
            file_path: final_path.to_string_lossy().to_string(),
            sha256: final_sha256,
            authenticode_status,
        })
    } else {
        emit_progress(
            app,
            UpdateProgressEvent {
                stage: "completed",
                downloaded_bytes: 0,
                total_bytes: None,
                percent: Some(100.0),
                speed_mb_s: None,
            },
        );
        Ok(UpdateInstallResult {
            launched_installer: false,
            file_path: final_path.to_string_lossy().to_string(),
            sha256: final_sha256,
            authenticode_status,
        })
    }
}

pub fn open_release_url(url: &str) -> Result<(), String> {
    let valid = validate_https_url(
        url,
        ALLOWED_RELEASE_PAGE_HOSTS,
        Some(GITHUB_RELEASE_PAGE_PREFIX),
    )?;
    win_imp::shell_open_verified_target(valid.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_release_json(tag: &str, draft: bool, prerelease: bool, include_sums: bool) -> String {
        let ver = tag.trim_start_matches('v');
        let sums = if include_sums {
            format!(
                r#",{{
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/edoflore/nexusmuxer/releases/download/{tag}/SHA256SUMS.txt",
                    "size": 512
                }}"#
            )
        } else {
            String::new()
        };
        format!(
            r#"{{
                "tag_name": "{tag}",
                "name": "NexusMuxer {tag}",
                "body": "Release notes for {tag}",
                "draft": {draft},
                "prerelease": {prerelease},
                "published_at": "2026-12-25T10:00:00Z",
                "html_url": "https://github.com/edoflore/nexusmuxer/releases/tag/{tag}",
                "assets": [
                    {{
                        "name": "NexusMuxer-v{ver}-Setup.exe",
                        "browser_download_url": "https://github.com/edoflore/nexusmuxer/releases/download/{tag}/NexusMuxer-v{ver}-Setup.exe",
                        "size": 120000000
                    }},
                    {{
                        "name": "NexusMuxer-v{ver}-Portable-x64.zip",
                        "browser_download_url": "https://github.com/edoflore/nexusmuxer/releases/download/{tag}/NexusMuxer-v{ver}-Portable-x64.zip",
                        "size": 115000000
                    }}{sums}
                ]
            }}"#
        )
    }

    #[test]
    fn validates_allowlisted_https_urls_and_rejects_attacks() {
        assert!(validate_https_url(
            GITHUB_LATEST_RELEASE_URL,
            ALLOWED_API_HOSTS,
            Some(GITHUB_LATEST_RELEASE_URL)
        )
        .is_ok());

        assert!(validate_https_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123?sig=abc",
            ALLOWED_DOWNLOAD_HOSTS,
            None
        )
        .is_ok());

        assert!(validate_https_url(
            "https://release-assets.githubusercontent.com/abc/NexusMuxer-v1.5.0-Setup.exe?token=xyz",
            ALLOWED_DOWNLOAD_HOSTS,
            None
        )
        .is_ok());

        // Reject HTTP downgrade
        assert!(validate_https_url("http://github.com/edoflore/nexusmuxer/releases", ALLOWED_DOWNLOAD_HOSTS, None).is_err());
        // Reject untrusted host
        assert!(validate_https_url("https://evil.example/NexusMuxer-v1.5.0-Setup.exe", ALLOWED_DOWNLOAD_HOSTS, None).is_err());
        // Reject embedded credentials
        assert!(validate_https_url("https://user:pass@github.com/edoflore/nexusmuxer/releases", ALLOWED_DOWNLOAD_HOSTS, None).is_err());
        // Reject non-default port
        assert!(validate_https_url("https://github.com:8443/edoflore/nexusmuxer/releases", ALLOWED_DOWNLOAD_HOSTS, None).is_err());
        // Reject foreign repository path when prefix required
        assert!(validate_https_url(
            "https://github.com/attacker/repo/releases/download/v1.5.0/Setup.exe",
            ALLOWED_DOWNLOAD_HOSTS,
            Some(GITHUB_ASSET_DOWNLOAD_PREFIX)
        )
        .is_err());
    }

    #[test]
    fn accepts_mixed_case_github_repo_urls_and_rejects_suffix_spoofing() {
        assert!(validate_https_url(
            "https://github.com/edoflore/NexusMuxer/releases/tag/v1.5.0",
            ALLOWED_RELEASE_PAGE_HOSTS,
            Some(GITHUB_RELEASE_PAGE_PREFIX)
        )
        .is_ok());
        assert!(validate_https_url(
            "https://github.com/edoflore/NexusMuxer/releases/download/v1.5.0/NexusMuxer-v1.5.0-Setup.exe",
            ALLOWED_DOWNLOAD_HOSTS,
            Some(GITHUB_ASSET_DOWNLOAD_PREFIX)
        )
        .is_ok());
        assert!(validate_https_url(
            "https://github.com/edoflore/NexusMuxer/releases-evil/tag/v1.5.0",
            ALLOWED_RELEASE_PAGE_HOSTS,
            Some(GITHUB_RELEASE_PAGE_PREFIX)
        )
        .is_err());

        let mixed_case_payload = r#"{
            "tag_name": "v1.5.0",
            "name": "NexusMuxer v1.5.0",
            "body": "Release notes",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-25T23:05:00Z",
            "html_url": "https://github.com/edoflore/NexusMuxer/releases/tag/v1.5.0",
            "assets": [
                {
                    "name": "NexusMuxer-v1.5.0-Setup.exe",
                    "browser_download_url": "https://github.com/edoflore/NexusMuxer/releases/download/v1.5.0/NexusMuxer-v1.5.0-Setup.exe",
                    "size": 182793264
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/edoflore/NexusMuxer/releases/download/v1.5.0/SHA256SUMS.txt",
                    "size": 286
                }
            ]
        }"#;
        let info = parse_github_release(
            mixed_case_payload,
            &Version::new(1, 4, 0),
            InstallKind::Installed,
        )
        .expect("mixed-case GitHub payload should be accepted")
        .expect("expected newer release");
        assert!(info.can_auto_install);
        assert_eq!(
            info.html_url,
            "https://github.com/edoflore/NexusMuxer/releases/tag/v1.5.0"
        );
        assert_eq!(
            info.asset_url.as_deref(),
            Some("https://github.com/edoflore/NexusMuxer/releases/download/v1.5.0/NexusMuxer-v1.5.0-Setup.exe")
        );
        assert_eq!(
            info.checksums_url.as_deref(),
            Some("https://github.com/edoflore/NexusMuxer/releases/download/v1.5.0/SHA256SUMS.txt")
        );
    }

    #[test]
    fn parses_sha256sums_strictly() {
        let digest_setup = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
        let digest_zip = "00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF";
        let txt = format!(
            "# comment\n{digest_setup}  NexusMuxer-v1.5.0-Setup.exe\n{digest_zip} *NexusMuxer-v1.5.0-Portable-x64.zip\nnotahash  NexusMuxer-v1.5.0-Bad.exe\n"
        );
        assert_eq!(
            parse_sha256sums(&txt, "NexusMuxer-v1.5.0-Setup.exe").as_deref(),
            Some(digest_setup)
        );
        assert_eq!(
            parse_sha256sums(&txt, "NexusMuxer-v1.5.0-Portable-x64.zip"),
            Some(digest_zip.to_ascii_lowercase())
        );
        assert_eq!(parse_sha256sums(&txt, "NexusMuxer-v1.5.0-Bad.exe"), None);
        assert_eq!(parse_sha256sums(&txt, "Missing.exe"), None);
    }

    #[test]
    fn constant_time_compare_works() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn parse_github_release_handles_versions_flags_and_checksums() {
        let current = Version::new(1, 4, 0);

        let newer = sample_release_json("v1.5.0", false, false, true);
        let info = parse_github_release(&newer, &current, InstallKind::Installed)
            .unwrap()
            .expect("expected newer release");
        assert_eq!(info.version, "1.5.0");
        assert_eq!(info.asset_name.as_deref(), Some("NexusMuxer-v1.5.0-Setup.exe"));
        assert!(info.can_auto_install);

        let portable = parse_github_release(&newer, &current, InstallKind::Portable)
            .unwrap()
            .expect("expected portable release");
        assert_eq!(
            portable.asset_name.as_deref(),
            Some("NexusMuxer-v1.5.0-Portable-x64.zip")
        );
        assert!(portable.can_auto_install);

        // Missing SHA256SUMS.txt disables automatic install
        let no_sums = sample_release_json("v1.5.0", false, false, false);
        let info_no_sums = parse_github_release(&no_sums, &current, InstallKind::Installed)
            .unwrap()
            .expect("expected release info");
        assert!(!info_no_sums.can_auto_install);

        // Same or older version -> None
        assert!(parse_github_release(&sample_release_json("v1.4.0", false, false, true), &current, InstallKind::Installed).unwrap().is_none());
        assert!(parse_github_release(&sample_release_json("v1.3.9", false, false, true), &current, InstallKind::Installed).unwrap().is_none());

        // Draft / prerelease / semver prerelease -> None
        assert!(parse_github_release(&sample_release_json("v1.5.0", true, false, true), &current, InstallKind::Installed).unwrap().is_none());
        assert!(parse_github_release(&sample_release_json("v1.5.0", false, true, true), &current, InstallKind::Installed).unwrap().is_none());
        assert!(parse_github_release(&sample_release_json("v1.5.0-rc.1", false, false, true), &current, InstallKind::Installed).unwrap().is_none());
    }

    #[test]
    fn disabled_auto_check_returns_disabled_without_network() {
        let res = check_for_updates(false, false, None).expect("should succeed offline");
        assert_eq!(res.status, "disabled");
        assert!(res.release.is_none());
    }

    #[test]
    fn parses_tag_from_web_release_redirect_url() {
        let (tag, ver, url) = parse_tag_from_release_page_url(
            "https://github.com/edoflore/nexusmuxer/releases/tag/v1.5.2",
        )
        .expect("lowercase repo URL should parse");
        assert_eq!(tag, "v1.5.2");
        assert_eq!(ver, Version::new(1, 5, 2));
        assert_eq!(
            url,
            "https://github.com/edoflore/nexusmuxer/releases/tag/v1.5.2"
        );

        let (tag_mc, ver_mc, url_mc) = parse_tag_from_release_page_url(
            "https://github.com/edoflore/NexusMuxer/releases/tag/v1.5.2",
        )
        .expect("mixed-case repo URL should parse");
        assert_eq!(tag_mc, "v1.5.2");
        assert_eq!(ver_mc, Version::new(1, 5, 2));
        assert_eq!(
            url_mc,
            "https://github.com/edoflore/NexusMuxer/releases/tag/v1.5.2"
        );

        // Reject invalid/prerelease/spoofed/HTTP URLs
        assert!(parse_tag_from_release_page_url(
            "http://github.com/edoflore/nexusmuxer/releases/tag/v1.5.2"
        )
        .is_err());
        assert!(parse_tag_from_release_page_url(
            "https://github.com/attacker/nexusmuxer/releases/tag/v1.5.2"
        )
        .is_err());
        assert!(parse_tag_from_release_page_url(
            "https://github.com/edoflore/nexusmuxer/releases/tag/v1.5.2-rc.1"
        )
        .is_err());
        assert!(parse_tag_from_release_page_url(
            "https://github.com/edoflore/nexusmuxer/releases/tag/v1.5.2/extra"
        )
        .is_err());
        assert!(parse_tag_from_release_page_url(
            "https://github.com/edoflore/nexusmuxer/releases/tag/not-semver"
        )
        .is_err());
    }

    #[test]
    fn builds_web_fallback_release_info_with_and_without_checksums() {
        let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sums = format!(
            "{digest}  NexusMuxer-v1.5.2-Setup.exe\n{digest}  NexusMuxer-v1.5.2-Portable-x64.zip\n"
        );
        let remote = Version::new(1, 5, 2);
        let current = Version::new(1, 5, 1);
        let html_url = "https://github.com/edoflore/NexusMuxer/releases/tag/v1.5.2";

        let installed = build_fallback_release_info(
            "v1.5.2",
            &remote,
            html_url,
            &current,
            InstallKind::Installed,
            Some(&sums),
        )
        .unwrap()
        .expect("expected update for installed");
        assert!(installed.can_auto_install);
        assert_eq!(installed.asset_name.as_deref(), Some("NexusMuxer-v1.5.2-Setup.exe"));
        assert_eq!(
            installed.asset_url.as_deref(),
            Some("https://github.com/edoflore/nexusmuxer/releases/download/v1.5.2/NexusMuxer-v1.5.2-Setup.exe")
        );

        let portable = build_fallback_release_info(
            "v1.5.2",
            &remote,
            html_url,
            &current,
            InstallKind::Portable,
            Some(&sums),
        )
        .unwrap()
        .expect("expected update for portable");
        assert!(portable.can_auto_install);
        assert_eq!(
            portable.asset_name.as_deref(),
            Some("NexusMuxer-v1.5.2-Portable-x64.zip")
        );

        let no_sums = build_fallback_release_info(
            "v1.5.2",
            &remote,
            html_url,
            &current,
            InstallKind::Installed,
            None,
        )
        .unwrap()
        .expect("expected update without checksums");
        assert!(!no_sums.can_auto_install);

        let up_to_date = build_fallback_release_info(
            "v1.5.2",
            &remote,
            html_url,
            &Version::new(1, 5, 2),
            InstallKind::Installed,
            Some(&sums),
        )
        .unwrap();
        assert!(up_to_date.is_none());
    }

    #[test]
    fn sanitizes_etag_and_rejects_header_injection() {
        assert_eq!(
            sanitize_etag("  W/\"abc123\"  ").as_deref(),
            Some("W/\"abc123\"")
        );
        assert_eq!(sanitize_etag(""), None);
        assert_eq!(sanitize_etag("   "), None);
        assert_eq!(sanitize_etag("\"abc\"\r\nX-Evil: 1"), None);
        assert_eq!(sanitize_etag("\"abc\"\n"), None);
        let too_long = "a".repeat(MAX_ETAG_LEN + 1);
        assert_eq!(sanitize_etag(&too_long), None);
    }

    #[test]
    fn formats_rate_limit_error_clearly() {
        let msg = format_rate_limit_error(403, Some(0), Some(1_000 + 900), None, 1_000, "timeout");
        assert!(msg.contains("rate limit"));
        assert!(msg.contains("HTTP 403"));
        assert!(msg.contains("retry in ~15 min"));
        assert!(msg.contains("timeout"));

        let msg_429 = format_rate_limit_error(429, None, None, Some(65), 1_000, "dns error");
        assert!(msg_429.contains("rate limit"));
        assert!(msg_429.contains("HTTP 429"));
        assert!(msg_429.contains("retry in ~2 min"));

        let msg_plain = format_rate_limit_error(403, Some(50), None, None, 1_000, "offline");
        assert!(!msg_plain.contains("rate limit"));
        assert!(msg_plain.contains("HTTP status 403"));
        assert!(msg_plain.contains("offline"));
    }

    #[test]
    fn speed_meter_uses_sliding_window_and_drops_initial_burst() {
        let mib = 1024u64 * 1024u64;
        let mut meter = SpeedMeter::new();

        // Warmup window suppresses premature spikes.
        assert!(meter.record(Duration::from_millis(100), 10 * mib).is_none());

        // Simulated initial burst (20 MiB in 0.5 s) followed by steady 5 MiB/s.
        let mut total = 20 * mib;
        let burst = meter
            .record(Duration::from_millis(500), total)
            .expect("after warmup speed should be reported");
        assert!(burst > 20.0, "expected initial burst > 20 MiB/s, got {burst}");

        let mut last = burst;
        for step in 1..=20 {
            let t = Duration::from_millis(500 + step * 250);
            total += (5 * mib) / 4; // 1.25 MiB per 0.25 s = 5 MiB/s
            last = meter.record(t, total).expect("speed should remain Some");
        }
        assert!(
            (last - 5.0).abs() < 0.3,
            "expected convergence near 5.0 MiB/s, got {last}"
        );

        // Drop to 2 MiB/s.
        for step in 1..=20 {
            let t = Duration::from_millis(5500 + step * 250);
            total += (2 * mib) / 4;
            last = meter.record(t, total).expect("speed should remain Some");
        }
        assert!(
            (last - 2.0).abs() < 0.3,
            "expected convergence near 2.0 MiB/s, got {last}"
        );

        // Rise to 10 MiB/s.
        for step in 1..=20 {
            let t = Duration::from_millis(10500 + step * 250);
            total += (10 * mib) / 4;
            last = meter.record(t, total).expect("speed should remain Some");
        }
        assert!(
            (last - 10.0).abs() < 0.3,
            "expected convergence near 10.0 MiB/s, got {last}"
        );
    }

    #[test]
    fn async_file_hash_writer_streams_preallocates_and_hashes() {
        let dir = std::env::temp_dir().join(format!(
            "nexmux-updater-test-{}-{}",
            std::process::id(),
            current_unix_seconds()
        ));
        let path = dir.join("stream.part");
        let cancel = Arc::new(AtomicBool::new(false));
        let total_expected: u64 = 600 * 1024;
        let writer = AsyncFileHashWriter::spawn(&path, Some(total_expected), cancel)
            .expect("spawn should succeed");

        let chunk_sizes = [200 * 1024usize, 250 * 1024usize, 150 * 1024usize];
        let mut seed: u8 = 0x3A;
        for sz in chunk_sizes {
            let mut buf = writer
                .acquire_buffer(&AtomicBool::new(false))
                .expect("acquire buffer");
            for b in buf[..sz].iter_mut() {
                *b = seed;
                seed = seed.wrapping_add(17);
            }
            writer.submit_buffer(buf, sz).expect("submit buffer");
        }

        let (written, digest) = writer
            .finish(Some(total_expected))
            .expect("finish should succeed");
        assert_eq!(written, total_expected);
        let meta = std::fs::metadata(&path).expect("output file should exist");
        assert_eq!(meta.len(), total_expected);
        let verify_digest = compute_file_sha256(&path).expect("re-hash should succeed");
        assert_eq!(digest, verify_digest);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_file_hash_writer_rejects_truncated_download_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!(
            "nexmux-updater-trunc-{}-{}",
            std::process::id(),
            current_unix_seconds()
        ));
        let path = dir.join("truncated.part");
        let cancel = Arc::new(AtomicBool::new(false));
        let writer =
            AsyncFileHashWriter::spawn(&path, Some(100_000), Arc::clone(&cancel))
                .expect("spawn should succeed");

        let mut buf = writer
            .acquire_buffer(cancel.as_ref())
            .expect("acquire buffer");
        buf[..10_000].fill(0x55);
        writer.submit_buffer(buf, 10_000).expect("submit buffer");

        let err = writer
            .finish(Some(100_000))
            .expect_err("truncated download must fail");
        assert!(
            err.contains("Incomplete update download"),
            "unexpected error: {err}"
        );
        assert!(!path.exists(), "truncated .part file must be deleted");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_file_hash_writer_cleans_up_on_cancel() {
        let dir = std::env::temp_dir().join(format!(
            "nexmux-updater-cancel-{}-{}",
            std::process::id(),
            current_unix_seconds()
        ));
        let path = dir.join("cancelled.part");
        let cancel = Arc::new(AtomicBool::new(false));
        let writer =
            AsyncFileHashWriter::spawn(&path, Some(64_000), Arc::clone(&cancel))
                .expect("spawn should succeed");

        cancel.store(true, Ordering::SeqCst);
        let msg = writer.abort_and_cleanup(
            "Update download cancelled by user.".to_string(),
            cancel.as_ref(),
        );
        assert!(msg.contains("cancelled"), "unexpected message: {msg}");
        assert!(!path.exists(), "cancelled .part file must be deleted");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
