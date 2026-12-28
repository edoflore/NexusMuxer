use nexusmuxer_protocol::{GpuDeviceInfo, GpuVendor, HardwareCapabilities, ToolKind};
use nexusmuxer_win32::Win32DisplayAdapter;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use tokio::process::Command;
use tracing::debug;

const HARDWARE_CACHE_FILENAME: &str = "hardware_cache.json";
const HARDWARE_CACHE_VERSION: u32 = 4;
const DEFAULT_CMD_TIMEOUT_SECS: u64 = 20;
const QSV_FEATURES_TIMEOUT_SECS: u64 = 30;

const HARDWARE_FINGERPRINT_TOOLS: &[ToolKind] = &[
    ToolKind::Ffmpeg,
    ToolKind::NvEncC,
    ToolKind::QsvEncC,
    ToolKind::VceEncC,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AdapterFingerprint {
    name: String,
    provider: Option<String>,
    driver_version: Option<String>,
    vram_mb: Option<u32>,
    matching_device_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ToolFingerprint {
    tool: ToolKind,
    path: String,
    file_size: u64,
    modified_unix_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HardwareFingerprint {
    cache_version: u32,
    adapters: Vec<AdapterFingerprint>,
    tools: Vec<ToolFingerprint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HardwareCacheFile {
    fingerprint: HardwareFingerprint,
    capabilities: HardwareCapabilities,
}

pub struct HardwareProber {
    tool_paths: HashMap<ToolKind, PathBuf>,
}

impl HardwareProber {
    pub fn new(tool_paths: HashMap<ToolKind, PathBuf>) -> Self {
        Self { tool_paths }
    }

    /// Probes GPU capabilities using the persistent disk cache when the system's
    /// display adapters and encoder binaries are unchanged.
    pub async fn probe(&self) -> HardwareCapabilities {
        self.probe_cached(false).await
    }

    /// Forces a live re-probe of all GPU backends and refreshes the persistent disk cache.
    pub async fn probe_fresh(&self) -> HardwareCapabilities {
        self.probe_cached(true).await
    }

    /// Probes GPU capabilities with optional persistent cache bypass (`force_refresh`).
    pub async fn probe_cached(&self, force_refresh: bool) -> HardwareCapabilities {
        let cache_path = default_hardware_cache_path();
        self.probe_with_cache_path(cache_path.as_deref(), force_refresh)
            .await
    }

    /// Testable entry point allowing an explicit cache file path.
    pub async fn probe_with_cache_path(
        &self,
        cache_path: Option<&Path>,
        force_refresh: bool,
    ) -> HardwareCapabilities {
        let adapters = tokio::task::spawn_blocking(nexusmuxer_win32::enumerate_display_adapters)
            .await
            .unwrap_or_default();

        let fingerprint = build_fingerprint(&adapters, &self.tool_paths);

        if !force_refresh {
            if let Some(mut cached) = load_hardware_cache(cache_path, &fingerprint) {
                if cached.cpu_logical_cores == 0 {
                    cached.cpu_logical_cores = std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(4);
                }
                if cached.max_supported_gpu_jobs == 0 && cached.has_any_gpu() {
                    cached.max_supported_gpu_jobs = estimate_max_supported_gpu_jobs(&cached);
                }
                debug!("Loaded GPU hardware capabilities from persistent cache");
                return cached;
            }
        }

        let (caps, probe_complete) = self.probe_fresh_with_adapters(&adapters).await;

        if probe_complete {
            if let Some(path) = cache_path {
                save_hardware_cache(
                    path,
                    &HardwareCacheFile {
                        fingerprint,
                        capabilities: caps.clone(),
                    },
                );
            }
        } else {
            debug!("Skipping hardware cache write because one or more GPU probes were incomplete");
        }

        caps
    }

    /// Probes NVIDIA (CUDA/NVENC/NVEncC), Intel Arc/QuickSync (QSV/QSVEncC),
    /// AMD Radeon/VCN (AMF/VCEEncC), and FFmpeg hwaccels in parallel, using the
    /// Windows Display Registry to skip absent vendors and avoid redundant CLI spawns.
    async fn probe_fresh_with_adapters(
        &self,
        adapters: &[Win32DisplayAdapter],
    ) -> (HardwareCapabilities, bool) {
        let nvencc_bin = self.tool_paths.get(&ToolKind::NvEncC).cloned();
        let qsvencc_bin = self.tool_paths.get(&ToolKind::QsvEncC).cloned();
        let vceencc_bin = self.tool_paths.get(&ToolKind::VceEncC).cloned();
        let ffmpeg_bin = self.tool_paths.get(&ToolKind::Ffmpeg).cloned();

        let registry_has_nvidia = adapters
            .iter()
            .any(|a| classify_adapter_vendor(a) == Some(GpuVendor::Nvidia));
        let intel_adapter_count = adapters
            .iter()
            .filter(|a| classify_adapter_vendor(a) == Some(GpuVendor::Intel))
            .count();
        let registry_has_intel = intel_adapter_count > 0;
        let registry_has_amd = adapters
            .iter()
            .any(|a| classify_adapter_vendor(a) == Some(GpuVendor::Amd));

        // If the registry returned no adapters (e.g. non-Windows or restricted env), probe all tools.
        let probe_all_fallback = adapters.is_empty();
        let should_probe_nvidia = registry_has_nvidia || probe_all_fallback;
        let should_probe_intel = registry_has_intel || probe_all_fallback;
        let should_probe_amd = registry_has_amd || probe_all_fallback;

        // On single-Intel setups, invoke `QSVEncC64 -d 1 --check-features` immediately in the first
        // parallel wave instead of waiting sequentially behind `--check-device`.
        let qsv_single_fast_path =
            should_probe_intel && intel_adapter_count == 1 && qsvencc_bin.is_some();

        let (
            nvencc_feats_0,
            smi_info,
            qsv_single_feats,
            qsv_devs_res,
            vce_devs_res,
            ff_caps,
            ffmpeg_nvenc_probe,
        ) = tokio::join!(
            async {
                if !should_probe_nvidia {
                    return None;
                }
                match &nvencc_bin {
                    Some(bin) => Some(
                        run_text_cmd_with_tool_timeout(
                            bin,
                            &["--check-features"],
                            Some((ToolKind::NvEncC, ffmpeg_bin.as_deref())),
                            DEFAULT_CMD_TIMEOUT_SECS,
                        )
                        .await,
                    ),
                    None => None,
                }
            },
            async {
                if !should_probe_nvidia {
                    return Err("skipped".into());
                }
                probe_nvidia_smi().await
            },
            async {
                if !qsv_single_fast_path {
                    return None;
                }
                let bin = qsvencc_bin.as_ref()?;
                Some(
                    run_text_cmd_with_tool_timeout(
                        bin,
                        &["-d", "1", "--check-features"],
                        Some((ToolKind::QsvEncC, ffmpeg_bin.as_deref())),
                        QSV_FEATURES_TIMEOUT_SECS,
                    )
                    .await,
                )
            },
            async {
                if !should_probe_intel || qsv_single_fast_path {
                    return None;
                }
                match &qsvencc_bin {
                    Some(bin) => Some(
                        run_text_cmd_with_tool_timeout(
                            bin,
                            &["--check-device"],
                            Some((ToolKind::QsvEncC, ffmpeg_bin.as_deref())),
                            DEFAULT_CMD_TIMEOUT_SECS,
                        )
                        .await,
                    ),
                    None => None,
                }
            },
            async {
                if !should_probe_amd {
                    return None;
                }
                match &vceencc_bin {
                    Some(bin) => Some(
                        run_text_cmd_with_tool_timeout(
                            bin,
                            &["--check-device"],
                            Some((ToolKind::VceEncC, ffmpeg_bin.as_deref())),
                            DEFAULT_CMD_TIMEOUT_SECS,
                        )
                        .await,
                    ),
                    None => None,
                }
            },
            async {
                match &ffmpeg_bin {
                    Some(bin) => probe_ffmpeg_hw_caps(bin).await,
                    None => FfmpegHwCaps::default(),
                }
            },
            async {
                if !should_probe_nvidia {
                    return None;
                }
                match &ffmpeg_bin {
                    Some(bin) => Some(probe_ffmpeg_nvenc_runtime(bin).await),
                    None => None,
                }
            }
        );

        let mut caps = HardwareCapabilities::default();
        caps.ffmpeg_cuda_hwaccel = ff_caps.cuda_hwaccel;
        caps.ffmpeg_qsv_hwaccel = ff_caps.qsv_hwaccel;
        caps.ffmpeg_amf_hwaccel = ff_caps.amf_hwaccel;
        caps.ffmpeg_d3d11va_hwaccel = ff_caps.d3d11va_hwaccel;

        let mut probe_complete = true;
        let mut all_gpus: Vec<GpuDeviceInfo> = Vec::new();

        // ------------------------------------------------------------------
        // 1. NVIDIA (nvidia-smi + NVEncC64 --check-features + FFmpeg *_nvenc)
        // ------------------------------------------------------------------
        if should_probe_nvidia {
            let mut nvidia_gpus: HashMap<u32, GpuDeviceInfo> = HashMap::new();
            let mut nvencc_feat_map: HashMap<u32, VendorEncFeatureFlags> = HashMap::new();

            if let Ok((driver, smi_gpus)) = smi_info {
                caps.driver_version = driver;
                for (id, name, vram_mb) in smi_gpus {
                    nvidia_gpus.insert(
                        id,
                        GpuDeviceInfo {
                            device_id: id,
                            vendor: GpuVendor::Nvidia,
                            name,
                            vram_mb,
                            driver_version: caps.driver_version.clone(),
                            supports_h264: ff_caps.h264_nvenc,
                            supports_hevc: ff_caps.hevc_nvenc,
                            supports_hevc_10bit: false,
                            supports_av1: false,
                            supports_dynamic_hdr_encode: false,
                            supports_h264_decode: false,
                            supports_hevc_decode: false,
                            supports_hevc_10bit_decode: false,
                            supports_av1_decode: false,
                            supports_vp9_decode: false,
                            is_integrated: false,
                        },
                    );
                }
            }

            let mut nvencc_header_detected = false;
            match nvencc_feats_0 {
                Some(Ok(text)) => {
                    let parsed_header = parse_nvencc_feature_device_header(&text);
                    let parsed_feat = parse_nvencc_features(&text);
                    if let Some((id, name, drv)) = parsed_header {
                        nvencc_header_detected = true;
                        caps.nvencc_available = true;
                        caps.cuda_available = true;
                        caps.nvenc_available = true;
                        caps.nvdec_available = true;
                        if caps.driver_version.is_none() {
                            caps.driver_version = drv.clone();
                        }
                        let entry = nvidia_gpus.entry(id).or_insert_with(|| GpuDeviceInfo {
                            device_id: id,
                            vendor: GpuVendor::Nvidia,
                            name,
                            vram_mb: None,
                            driver_version: drv.or_else(|| caps.driver_version.clone()),
                            supports_h264: false,
                            supports_hevc: false,
                            supports_hevc_10bit: false,
                            supports_av1: false,
                            supports_dynamic_hdr_encode: false,
                            supports_h264_decode: false,
                            supports_hevc_decode: false,
                            supports_hevc_10bit_decode: false,
                            supports_av1_decode: false,
                            supports_vp9_decode: false,
                            is_integrated: false,
                        });
                        if entry.driver_version.is_none() {
                            entry.driver_version = caps.driver_version.clone();
                        }
                        nvencc_feat_map.insert(id, parsed_feat);
                    } else if parsed_feat.h264 || parsed_feat.hevc || parsed_feat.av1 {
                        caps.nvencc_available = true;
                        caps.cuda_available = true;
                        caps.nvenc_available = true;
                        caps.nvdec_available = true;
                        nvencc_feat_map.insert(0, parsed_feat);
                    }
                }
                Some(Err(e)) => {
                    if registry_has_nvidia {
                        probe_complete = false;
                        caps.warnings.push(format!("NVEncC check-features: {e}"));
                    } else {
                        debug!("NVEncC --check-features unavailable: {e}");
                    }
                }
                None => {
                    if !nvidia_gpus.is_empty() || registry_has_nvidia {
                        caps.warnings.push(
                            "NVIDIA GPU detected, but NVEncC64.exe not found in tools\\nvencc."
                                .into(),
                        );
                    }
                }
            }

            // Fallback: only invoke `NVEncC64 --check-device` if neither `nvidia-smi` nor
            // `--check-features` produced any device entries.
            if nvencc_bin.is_some() && nvidia_gpus.is_empty() && !nvencc_header_detected {
                if let Some(bin) = &nvencc_bin {
                    match run_text_cmd_with_tool_timeout(
                        bin,
                        &["--check-device"],
                        Some((ToolKind::NvEncC, ffmpeg_bin.as_deref())),
                        DEFAULT_CMD_TIMEOUT_SECS,
                    )
                    .await
                    {
                        Ok(text) => {
                            let parsed = parse_nvencc_devices(&text);
                            if !parsed.is_empty() {
                                caps.nvencc_available = true;
                                caps.cuda_available = true;
                                caps.nvenc_available = true;
                                caps.nvdec_available = true;
                                for (id, name, vram_mb) in parsed {
                                    nvidia_gpus.entry(id).or_insert_with(|| GpuDeviceInfo {
                                        device_id: id,
                                        vendor: GpuVendor::Nvidia,
                                        name,
                                        vram_mb,
                                        driver_version: caps.driver_version.clone(),
                                        supports_h264: false,
                                        supports_hevc: false,
                                        supports_hevc_10bit: false,
                                        supports_av1: false,
                                        supports_dynamic_hdr_encode: false,
                                        supports_h264_decode: false,
                                        supports_hevc_decode: false,
                                        supports_hevc_10bit_decode: false,
                                        supports_av1_decode: false,
                                        supports_vp9_decode: false,
                                        is_integrated: false,
                                    });
                                }
                            } else if registry_has_nvidia {
                                caps.warnings.push(
                                    "NVEncC found, but no compatible NVIDIA GPU was detected."
                                        .into(),
                                );
                            }
                        }
                        Err(e) => {
                            if registry_has_nvidia {
                                probe_complete = false;
                                caps.warnings.push(format!("NVEncC check-device: {e}"));
                            }
                        }
                    }
                }
            }

            // Query per-device NVEncC features for any extra NVIDIA GPUs beyond #0 in parallel.
            if let Some(bin) = &nvencc_bin {
                let extra_ids: Vec<u32> = nvidia_gpus
                    .keys()
                    .copied()
                    .filter(|id| !nvencc_feat_map.contains_key(id))
                    .collect();
                if !extra_ids.is_empty() {
                    let mut tasks = Vec::with_capacity(extra_ids.len());
                    for id in extra_ids {
                        let bin_owned = bin.clone();
                        let ff_owned = ffmpeg_bin.clone();
                        tasks.push(async move {
                            let id_arg = id.to_string();
                            let res = run_text_cmd_with_tool_timeout(
                                &bin_owned,
                                &["--check-features", &id_arg],
                                Some((ToolKind::NvEncC, ff_owned.as_deref())),
                                DEFAULT_CMD_TIMEOUT_SECS,
                            )
                            .await;
                            (id, res)
                        });
                    }
                    for (id, res) in futures_join_all(tasks).await {
                        match res {
                            Ok(text) => {
                                nvencc_feat_map.insert(id, parse_nvencc_features(&text));
                            }
                            Err(e) => {
                                probe_complete = false;
                                debug!("NVEncC --check-features {id} unavailable: {e}");
                            }
                        }
                    }
                }
            }

            for (id, gpu) in nvidia_gpus.iter_mut() {
                if let Some(reg) = match_registry_adapter(adapters, GpuVendor::Nvidia, &gpu.name) {
                    if gpu.vram_mb.is_none() {
                        gpu.vram_mb = reg.vram_mb;
                    }
                    if gpu.driver_version.is_none() {
                        gpu.driver_version = reg.driver_version.clone();
                    }
                    if caps.driver_version.is_none() {
                        caps.driver_version = reg.driver_version.clone();
                    }
                }
                if let Some(feat) = nvencc_feat_map.get(id) {
                    apply_feature_flags(gpu, feat);
                }
                gpu.is_integrated = is_integrated_gpu(gpu);
            }

            if ff_caps.h264_nvenc || ff_caps.hevc_nvenc {
                match ffmpeg_nvenc_probe {
                    Some(FfmpegNvencProbeResult::Available) => {
                        caps.ffmpeg_nvenc_available = true;
                        caps.nvenc_available = true;
                    }
                    Some(FfmpegNvencProbeResult::TimedOut) => {
                        probe_complete = false;
                        caps.ffmpeg_nvenc_available = false;
                    }
                    Some(ref res) => {
                        caps.ffmpeg_nvenc_available = false;
                        if !nvidia_gpus.is_empty() || caps.nvencc_available || registry_has_nvidia {
                            caps.ffmpeg_nvenc_error = format_ffmpeg_nvenc_error(
                                res,
                                caps.driver_version.as_deref(),
                                caps.nvencc_available,
                            );
                            if let Some(msg) = &caps.ffmpeg_nvenc_error {
                                caps.warnings.push(msg.clone());
                            }
                        }
                    }
                    None => {
                        caps.ffmpeg_nvenc_available = false;
                    }
                }
            } else {
                caps.ffmpeg_nvenc_available = false;
            }

            if !nvidia_gpus.is_empty() && !caps.cuda_available {
                caps.cuda_available = ff_caps.cuda_hwaccel;
                caps.nvdec_available = ff_caps.cuda_hwaccel;
                caps.nvenc_available = caps.ffmpeg_nvenc_available;
            }
            all_gpus.extend(nvidia_gpus.into_values());
        }

        // ------------------------------------------------------------------
        // 2. Intel Arc / QuickSync (QSVEncC64 + FFmpeg *_qsv)
        // ------------------------------------------------------------------
        if should_probe_intel {
            let mut intel_gpus: Vec<GpuDeviceInfo> = Vec::new();
            if qsv_single_fast_path {
                match qsv_single_feats {
                    Some(Ok(text)) => {
                        let feat = parse_qsvencc_features(&text);
                        let reg_fallback = adapters
                            .iter()
                            .find(|a| classify_adapter_vendor(a) == Some(GpuVendor::Intel));
                        let (parsed_name, parsed_drv) = parse_qsvencc_gpu_line(&text)
                            .unwrap_or_else(|| {
                                (
                                    reg_fallback
                                        .map(|r| r.name.clone())
                                        .unwrap_or_else(|| "Intel QuickSync Device #1".into()),
                                    reg_fallback.and_then(|r| r.driver_version.clone()),
                                )
                            });

                        if feat.h264 || feat.hevc || feat.av1 || feat.has_any_decode() {
                            caps.qsvencc_available = true;
                            caps.qsv_available = true;
                            let reg = match_registry_adapter(adapters, GpuVendor::Intel, &parsed_name)
                                .or(reg_fallback);
                            let drv = parsed_drv.or_else(|| reg.and_then(|r| r.driver_version.clone()));
                            if caps.intel_driver_version.is_none() {
                                caps.intel_driver_version = drv.clone();
                            }
                            let mut gpu = GpuDeviceInfo {
                                device_id: 1,
                                vendor: GpuVendor::Intel,
                                name: parsed_name,
                                vram_mb: reg.and_then(|r| r.vram_mb),
                                driver_version: drv,
                                supports_h264: false,
                                supports_hevc: false,
                                supports_hevc_10bit: false,
                                supports_av1: false,
                                supports_dynamic_hdr_encode: false,
                                supports_h264_decode: false,
                                supports_hevc_decode: false,
                                supports_hevc_10bit_decode: false,
                                supports_av1_decode: false,
                                supports_vp9_decode: false,
                                is_integrated: false,
                            };
                            apply_feature_flags(&mut gpu, &feat);
                            gpu.is_integrated = is_integrated_gpu(&gpu);
                            intel_gpus.push(gpu);
                        } else {
                            // Fast-path output didn't expose feature flags; double-check device list.
                            if let Some(bin) = &qsvencc_bin {
                                match run_text_cmd_with_tool_timeout(
                                    bin,
                                    &["--check-device"],
                                    Some((ToolKind::QsvEncC, ffmpeg_bin.as_deref())),
                                    DEFAULT_CMD_TIMEOUT_SECS,
                                )
                                .await
                                {
                                    Ok(dev_text) if !parse_qsvencc_devices(&dev_text).is_empty() => {
                                        probe_complete = false;
                                        caps.warnings.push(
                                            "QSVEncC detected Intel GPU, but --check-features returned no codec flags."
                                                .into(),
                                        );
                                    }
                                    Ok(_) => {
                                        debug!("QSVEncC found, but no compatible Intel QuickSync GPU was detected.");
                                    }
                                    Err(e) => {
                                        probe_complete = false;
                                        caps.warnings.push(format!("QSVEncC check-device: {e}"));
                                    }
                                }
                            }
                        }
                    }
                    Some(Err(e)) => {
                        probe_complete = false;
                        caps.warnings.push(format!("QSVEncC check-features: {e}"));
                    }
                    None => {}
                }
            } else {
                match qsv_devs_res {
                    Some(Ok(text)) => {
                        let parsed = parse_qsvencc_devices(&text);
                        if !parsed.is_empty() {
                            caps.qsvencc_available = true;
                            caps.qsv_available = true;

                            let bin_ref = qsvencc_bin.as_deref();
                            let ff_ref = ffmpeg_bin.as_deref();
                            let mut feat_tasks = Vec::with_capacity(parsed.len());
                            for (id, name) in parsed {
                                let bin_owned = bin_ref.map(Path::to_path_buf);
                                let ff_owned = ff_ref.map(Path::to_path_buf);
                                feat_tasks.push(async move {
                                    let feat = match bin_owned {
                                        Some(bin) => {
                                            let id_arg = id.to_string();
                                            match run_text_cmd_with_tool_timeout(
                                                &bin,
                                                &["-d", &id_arg, "--check-features"],
                                                Some((ToolKind::QsvEncC, ff_owned.as_deref())),
                                                QSV_FEATURES_TIMEOUT_SECS,
                                            )
                                            .await
                                            {
                                                Ok(t) => Some(parse_qsvencc_features(&t)),
                                                Err(e) => {
                                                    debug!("QSVEncC -d {id} --check-features unavailable: {e}");
                                                    None
                                                }
                                            }
                                        }
                                        None => None,
                                    };
                                    (id, name, feat)
                                });
                            }

                            let results = futures_join_all(feat_tasks).await;
                            for (id, name, feat_opt) in results {
                                let reg =
                                    match_registry_adapter(adapters, GpuVendor::Intel, &name);
                                let drv = reg.and_then(|r| r.driver_version.clone());
                                if caps.intel_driver_version.is_none() {
                                    caps.intel_driver_version = drv.clone();
                                }
                                let vram_mb = reg.and_then(|r| r.vram_mb);
                                let mut gpu = GpuDeviceInfo {
                                    device_id: id,
                                    vendor: GpuVendor::Intel,
                                    name,
                                    vram_mb,
                                    driver_version: drv,
                                    supports_h264: ff_caps.h264_qsv,
                                    supports_hevc: ff_caps.hevc_qsv,
                                    supports_hevc_10bit: false,
                                    supports_av1: false,
                                    supports_dynamic_hdr_encode: false,
                                    supports_h264_decode: false,
                                    supports_hevc_decode: false,
                                    supports_hevc_10bit_decode: false,
                                    supports_av1_decode: false,
                                    supports_vp9_decode: false,
                                    is_integrated: false,
                                };
                                match feat_opt {
                                    Some(f) => apply_feature_flags(&mut gpu, &f),
                                    None => {
                                        // Never trust FFmpeg's compiled-in `av1_qsv` without hardware feature confirmation.
                                        probe_complete = false;
                                    }
                                }
                                gpu.is_integrated = is_integrated_gpu(&gpu);
                                intel_gpus.push(gpu);
                            }
                        } else if registry_has_intel {
                            debug!("QSVEncC found, but no compatible Intel QuickSync GPU was detected.");
                        }
                    }
                    Some(Err(e)) => {
                        if registry_has_intel {
                            probe_complete = false;
                            caps.warnings.push(format!("QSVEncC check-device: {e}"));
                        }
                    }
                    None => {
                        if qsvencc_bin.is_none()
                            && registry_has_intel
                            && (ff_caps.hevc_qsv || ff_caps.h264_qsv)
                        {
                            caps.qsv_available = true;
                            for (idx, reg) in adapters
                                .iter()
                                .filter(|a| classify_adapter_vendor(a) == Some(GpuVendor::Intel))
                                .enumerate()
                            {
                                if caps.intel_driver_version.is_none() {
                                    caps.intel_driver_version = reg.driver_version.clone();
                                }
                                let mut gpu = GpuDeviceInfo {
                                    device_id: (idx as u32) + 1,
                                    vendor: GpuVendor::Intel,
                                    name: reg.name.clone(),
                                    vram_mb: reg.vram_mb,
                                    driver_version: reg.driver_version.clone(),
                                    supports_h264: ff_caps.h264_qsv,
                                    supports_hevc: ff_caps.hevc_qsv,
                                    supports_hevc_10bit: ff_caps.hevc_qsv,
                                    supports_av1: false,
                                    supports_dynamic_hdr_encode: false,
                                    supports_h264_decode: false,
                                    supports_hevc_decode: false,
                                    supports_hevc_10bit_decode: false,
                                    supports_av1_decode: false,
                                    supports_vp9_decode: false,
                                    is_integrated: false,
                                };
                                gpu.is_integrated = is_integrated_gpu(&gpu);
                                intel_gpus.push(gpu);
                            }
                            caps.warnings.push(
                                "Intel GPU detected, but QSVEncC64.exe not found in tools\\qsvencc."
                                    .into(),
                            );
                        }
                    }
                }
            }
            all_gpus.extend(intel_gpus);
        }

        // ------------------------------------------------------------------
        // 3. AMD Radeon / VCN (VCEEncC64 + FFmpeg *_amf)
        // ------------------------------------------------------------------
        if should_probe_amd {
            let mut amd_gpus: Vec<GpuDeviceInfo> = Vec::new();
            match vce_devs_res {
                Some(Ok(text)) => {
                    let parsed = parse_vceencc_devices(&text);
                    if !parsed.is_empty() {
                        caps.vceencc_available = true;
                        caps.amf_available = true;

                        let bin_ref = vceencc_bin.as_deref();
                        let ff_ref = ffmpeg_bin.as_deref();
                        let mut feat_tasks = Vec::with_capacity(parsed.len());
                        for (id, name) in parsed {
                            let bin_owned = bin_ref.map(Path::to_path_buf);
                            let ff_owned = ff_ref.map(Path::to_path_buf);
                            feat_tasks.push(async move {
                                let feat = match bin_owned {
                                    Some(bin) => {
                                        let id_arg = id.to_string();
                                        match run_text_cmd_with_tool_timeout(
                                            &bin,
                                            &["--check-features", &id_arg],
                                            Some((ToolKind::VceEncC, ff_owned.as_deref())),
                                            DEFAULT_CMD_TIMEOUT_SECS,
                                        )
                                        .await
                                        {
                                            Ok(t) => Some(parse_vceencc_features(&t)),
                                            Err(e) => {
                                                debug!("VCEEncC --check-features {id} unavailable: {e}");
                                                None
                                            }
                                        }
                                    }
                                    None => None,
                                };
                                (id, name, feat)
                            });
                        }

                        let results = futures_join_all(feat_tasks).await;
                        for (id, name, feat_opt) in results {
                            let reg = match_registry_adapter(adapters, GpuVendor::Amd, &name);
                            let drv = reg.and_then(|r| r.driver_version.clone());
                            if caps.amd_driver_version.is_none() {
                                caps.amd_driver_version = drv.clone();
                            }
                            let vram_mb = reg.and_then(|r| r.vram_mb);
                            let mut gpu = GpuDeviceInfo {
                                device_id: id,
                                vendor: GpuVendor::Amd,
                                name,
                                vram_mb,
                                driver_version: drv,
                                supports_h264: ff_caps.h264_amf,
                                supports_hevc: ff_caps.hevc_amf,
                                supports_hevc_10bit: false,
                                supports_av1: false,
                                supports_dynamic_hdr_encode: false,
                                supports_h264_decode: false,
                                supports_hevc_decode: false,
                                supports_hevc_10bit_decode: false,
                                supports_av1_decode: false,
                                supports_vp9_decode: false,
                                is_integrated: false,
                            };
                            match feat_opt {
                                Some(f) => apply_feature_flags(&mut gpu, &f),
                                None => {
                                    probe_complete = false;
                                }
                            }
                            gpu.is_integrated = is_integrated_gpu(&gpu);
                            amd_gpus.push(gpu);
                        }
                    } else if registry_has_amd {
                        debug!("VCEEncC found, but no compatible AMD GPU was detected.");
                    }
                }
                Some(Err(e)) => {
                    if registry_has_amd {
                        probe_complete = false;
                        caps.warnings.push(format!("VCEEncC check-device: {e}"));
                    }
                }
                None => {
                    if vceencc_bin.is_none()
                        && registry_has_amd
                        && (ff_caps.hevc_amf || ff_caps.h264_amf)
                    {
                        caps.amf_available = true;
                        for (idx, reg) in adapters
                            .iter()
                            .filter(|a| classify_adapter_vendor(a) == Some(GpuVendor::Amd))
                            .enumerate()
                        {
                            if caps.amd_driver_version.is_none() {
                                caps.amd_driver_version = reg.driver_version.clone();
                            }
                            let mut gpu = GpuDeviceInfo {
                                device_id: idx as u32,
                                vendor: GpuVendor::Amd,
                                name: reg.name.clone(),
                                vram_mb: reg.vram_mb,
                                driver_version: reg.driver_version.clone(),
                                supports_h264: ff_caps.h264_amf,
                                supports_hevc: ff_caps.hevc_amf,
                                supports_hevc_10bit: ff_caps.hevc_amf,
                                supports_av1: false,
                                supports_dynamic_hdr_encode: false,
                                supports_h264_decode: false,
                                supports_hevc_decode: false,
                                supports_hevc_10bit_decode: false,
                                supports_av1_decode: false,
                                supports_vp9_decode: false,
                                is_integrated: false,
                            };
                            gpu.is_integrated = is_integrated_gpu(&gpu);
                            amd_gpus.push(gpu);
                        }
                        caps.warnings.push(
                            "AMD GPU detected, but VCEEncC64.exe not found in tools\\vceencc."
                                .into(),
                        );
                    }
                }
            }
            all_gpus.extend(amd_gpus);
        }

        sort_gpus_discrete_first(&mut all_gpus);

        if all_gpus.is_empty() && nvencc_bin.is_none() && qsvencc_bin.is_none() && vceencc_bin.is_none()
        {
            caps.warnings.push(
                "No standalone GPU encoder found (NVEncC64 / QSVEncC64 / VCEEncC64).".into(),
            );
        }

        let max_vram = all_gpus.iter().filter_map(|g| g.vram_mb).max().unwrap_or(0);
        caps.gpus = all_gpus;

        caps.cpu_logical_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);

        caps.recommended_max_gpu_jobs = if !caps.has_any_gpu() {
            0
        } else if caps.gpus.len() >= 2 || max_vram >= 8192 {
            2
        } else {
            1
        };

        caps.max_supported_gpu_jobs = estimate_max_supported_gpu_jobs(&caps);

        (caps, probe_complete)
    }
}

fn parse_driver_major_version(raw: Option<&str>) -> u32 {
    let Some(s) = raw else {
        return 0;
    };
    let trimmed = s.trim();
    let mut digits = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            break;
        }
    }
    digits.parse::<u32>().unwrap_or(0)
}

fn is_workstation_nvidia_gpu(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.contains("quadro")
        || low.contains("tesla")
        || low.contains("rtx a")
        || low.contains("rtx 4000")
        || low.contains("rtx 5000")
        || low.contains("rtx 6000")
        || low.contains("ada generation")
        || low.contains("l40")
        || low.contains("a100")
        || low.contains("a40")
        || low.contains("a10")
        || low.contains("h100")
}

/// Estimates the maximum number of concurrent GPU encoding/processing jobs supported
/// across detected GPUs, accounting for driver session caps, media engines, and VRAM.
pub fn estimate_max_supported_gpu_jobs(caps: &HardwareCapabilities) -> usize {
    if !caps.has_any_gpu() {
        return 0;
    }
    if caps.gpus.is_empty() {
        return caps.recommended_max_gpu_jobs.max(2);
    }

    let encode_capable: Vec<&GpuDeviceInfo> = caps
        .gpus
        .iter()
        .filter(|g| g.supports_h264 || g.supports_hevc || g.supports_av1)
        .collect();
    let target_gpus: Vec<&GpuDeviceInfo> = if encode_capable.is_empty() {
        caps.gpus.iter().collect()
    } else {
        encode_capable
    };

    let mut total = 0usize;
    for gpu in target_gpus {
        let cap = match gpu.vendor {
            GpuVendor::Nvidia => {
                let driver_cap = if is_workstation_nvidia_gpu(&gpu.name) {
                    16
                } else {
                    let major = parse_driver_major_version(
                        gpu.driver_version.as_deref().or(caps.driver_version.as_deref()),
                    );
                    if major >= 550 {
                        8
                    } else if major >= 528 {
                        5
                    } else if major > 0 {
                        3
                    } else {
                        8
                    }
                };
                let vram_cap = gpu
                    .vram_mb
                    .map(|mb| (mb / 1024).clamp(1, 16) as usize)
                    .unwrap_or(driver_cap);
                driver_cap.min(vram_cap).max(1)
            }
            GpuVendor::Intel => {
                if !gpu.is_integrated {
                    gpu.vram_mb
                        .map(|mb| (mb / 1024).clamp(2, 8) as usize)
                        .unwrap_or(4)
                } else {
                    4
                }
            }
            GpuVendor::Amd => {
                if !gpu.is_integrated {
                    gpu.vram_mb
                        .map(|mb| (mb / 1024).clamp(2, 8) as usize)
                        .unwrap_or(4)
                } else {
                    3
                }
            }
        };
        total += cap;
    }

    total.clamp(1, 32)
}

fn default_hardware_cache_path() -> Option<PathBuf> {
    nexusmuxer_win32::default_data_dir().map(|d| d.join(HARDWARE_CACHE_FILENAME))
}

fn build_fingerprint(
    adapters: &[Win32DisplayAdapter],
    tool_paths: &HashMap<ToolKind, PathBuf>,
) -> HardwareFingerprint {
    let mut adapter_fps: Vec<AdapterFingerprint> = adapters
        .iter()
        .map(|a| AdapterFingerprint {
            name: a.name.clone(),
            provider: a.provider.clone(),
            driver_version: a.driver_version.clone(),
            vram_mb: a.vram_mb,
            matching_device_id: a.matching_device_id.clone(),
        })
        .collect();
    adapter_fps.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.matching_device_id.cmp(&b.matching_device_id))
            .then_with(|| a.driver_version.cmp(&b.driver_version))
    });

    let mut tool_fps = Vec::new();
    for &tool in HARDWARE_FINGERPRINT_TOOLS {
        if let Some(path) = tool_paths.get(&tool) {
            if let Ok(meta) = std::fs::metadata(path) {
                let modified_unix_secs = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                tool_fps.push(ToolFingerprint {
                    tool,
                    path: path.to_string_lossy().to_ascii_lowercase(),
                    file_size: meta.len(),
                    modified_unix_secs,
                });
            }
        }
    }
    tool_fps.sort_by(|a, b| a.path.cmp(&b.path));

    HardwareFingerprint {
        cache_version: HARDWARE_CACHE_VERSION,
        adapters: adapter_fps,
        tools: tool_fps,
    }
}

fn load_hardware_cache(
    cache_path: Option<&Path>,
    expected: &HardwareFingerprint,
) -> Option<HardwareCapabilities> {
    let path = cache_path?;
    let raw = std::fs::read_to_string(path).ok()?;
    let cached: HardwareCacheFile = serde_json::from_str(&raw).ok()?;
    if cached.fingerprint == *expected {
        Some(cached.capabilities)
    } else {
        None
    }
}

fn save_hardware_cache(cache_path: &Path, entry: &HardwareCacheFile) {
    if let Some(parent) = cache_path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let Ok(json) = serde_json::to_string_pretty(entry) else {
        return;
    };
    let part = cache_path.with_file_name("hardware_cache.part.json");
    if std::fs::write(&part, json).is_ok() {
        if cache_path.exists() {
            let _ = std::fs::remove_file(cache_path);
        }
        let _ = std::fs::rename(&part, cache_path);
    }
}

fn apply_feature_flags(gpu: &mut GpuDeviceInfo, feat: &VendorEncFeatureFlags) {
    gpu.supports_h264 = feat.h264;
    gpu.supports_hevc = feat.hevc;
    gpu.supports_hevc_10bit = feat.hevc_10bit;
    gpu.supports_av1 = feat.av1;
    gpu.supports_dynamic_hdr_encode = feat.hevc_10bit || feat.av1;
    gpu.supports_h264_decode = feat.decode_h264;
    gpu.supports_hevc_decode = feat.decode_hevc;
    gpu.supports_hevc_10bit_decode = feat.decode_hevc_10bit;
    gpu.supports_av1_decode = feat.decode_av1;
    gpu.supports_vp9_decode = feat.decode_vp9;
}

/// Runs a small Vec of homogeneous futures sequentially-spawned on tokio in parallel
/// without pulling in the external `futures` crate.
async fn futures_join_all<F, T>(futs: Vec<F>) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let mut handles = Vec::with_capacity(futs.len());
    for fut in futs {
        handles.push(tokio::spawn(fut));
    }
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(item) = h.await {
            out.push(item);
        }
    }
    out
}

#[derive(Default)]
struct FfmpegHwCaps {
    cuda_hwaccel: bool,
    qsv_hwaccel: bool,
    amf_hwaccel: bool,
    d3d11va_hwaccel: bool,
    h264_nvenc: bool,
    hevc_nvenc: bool,
    h264_qsv: bool,
    hevc_qsv: bool,
    h264_amf: bool,
    hevc_amf: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct VendorEncFeatureFlags {
    h264: bool,
    hevc: bool,
    hevc_10bit: bool,
    av1: bool,
    decode_h264: bool,
    decode_hevc: bool,
    decode_hevc_10bit: bool,
    decode_av1: bool,
    decode_vp9: bool,
}

impl VendorEncFeatureFlags {
    fn has_any_decode(&self) -> bool {
        self.decode_h264
            || self.decode_hevc
            || self.decode_hevc_10bit
            || self.decode_av1
            || self.decode_vp9
    }
}

fn classify_adapter_vendor(adapter: &Win32DisplayAdapter) -> Option<GpuVendor> {
    let combined = format!(
        "{} {}",
        adapter.provider.as_deref().unwrap_or(""),
        adapter.name
    )
    .to_ascii_lowercase();
    if combined.contains("nvidia") || combined.contains("geforce") || combined.contains("quadro") {
        Some(GpuVendor::Nvidia)
    } else if combined.contains("intel")
        || combined.contains("arc")
        || combined.contains("iris")
        || combined.contains("uhd graphics")
    {
        Some(GpuVendor::Intel)
    } else if combined.contains("amd")
        || combined.contains("advanced micro devices")
        || combined.contains("radeon")
        || combined.contains("ati")
    {
        Some(GpuVendor::Amd)
    } else {
        None
    }
}

fn normalize_adapter_tokens(name: &str) -> Vec<String> {
    name.to_ascii_lowercase()
        .replace("(r)", "")
        .replace("(tm)", "")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn match_registry_adapter<'a>(
    adapters: &'a [Win32DisplayAdapter],
    vendor: GpuVendor,
    gpu_name: &str,
) -> Option<&'a Win32DisplayAdapter> {
    let target_tokens = normalize_adapter_tokens(gpu_name);
    let mut best: Option<(usize, &'a Win32DisplayAdapter)> = None;

    for adapter in adapters {
        if classify_adapter_vendor(adapter) != Some(vendor) {
            continue;
        }
        let cand_tokens = normalize_adapter_tokens(&adapter.name);
        let overlap = target_tokens
            .iter()
            .filter(|t| cand_tokens.contains(*t))
            .count();
        let score = overlap * 10 + usize::from(adapter.vram_mb.is_some());
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, adapter));
        }
    }

    best.map(|(_, a)| a)
}

fn is_integrated_gpu(gpu: &GpuDeviceInfo) -> bool {
    let low = gpu.name.to_ascii_lowercase();
    match gpu.vendor {
        GpuVendor::Nvidia => false,
        GpuVendor::Intel => {
            !low.contains("arc")
                && (low.contains("uhd")
                    || low.contains("hd graphics")
                    || low.contains("iris")
                    || low.contains("xe graphics")
                    || low.ends_with("graphics"))
        }
        GpuVendor::Amd => {
            let vram = gpu.vram_mb.unwrap_or(0);
            vram < 2048
                && (low.contains("radeon(tm) graphics")
                    || low.contains("radeon graphics")
                    || low.contains("vega")
                    || low.contains("780m")
                    || low.contains("680m"))
        }
    }
}

fn vendor_priority(vendor: GpuVendor) -> u8 {
    match vendor {
        GpuVendor::Nvidia => 0,
        GpuVendor::Intel => 1,
        GpuVendor::Amd => 2,
    }
}

fn sort_gpus_discrete_first(gpus: &mut [GpuDeviceInfo]) {
    gpus.sort_by(|a, b| {
        let a_igpu = is_integrated_gpu(a);
        let b_igpu = is_integrated_gpu(b);
        a_igpu
            .cmp(&b_igpu)
            .then_with(|| b.vram_mb.unwrap_or(0).cmp(&a.vram_mb.unwrap_or(0)))
            .then_with(|| vendor_priority(a.vendor).cmp(&vendor_priority(b.vendor)))
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
}

fn parse_nvencc_devices(text: &str) -> Vec<(u32, String, Option<u32>)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(hash_idx) = trimmed.find('#') else {
            continue;
        };
        let after_hash = &trimmed[hash_idx + 1..];
        let Some((id_str, rest)) = after_hash.split_once(':') else {
            continue;
        };
        let Ok(id) = id_str.trim().parse::<u32>() else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        let name = rest
            .split('(')
            .next()
            .unwrap_or(rest)
            .trim()
            .to_string();

        // Extract VRAM in MB if reported in parentheses, e.g. "(..., 16376 MB)"
        let vram_mb = rest.find("MB").and_then(|mb_idx| {
            rest[..mb_idx]
                .split(|c: char| !c.is_ascii_digit())
                .rfind(|tok| !tok.is_empty())
                .and_then(|n| n.parse::<u32>().ok())
        });

        out.push((id, name, vram_mb));
    }
    out
}

/// Parses `#0: NVIDIA GeForce RTX 2060 (1920 cores, 1560 MHz)[PCIe3x16][591.44]`
/// from `NVEncC64 --check-features` output.
fn parse_nvencc_feature_device_header(text: &str) -> Option<(u32, String, Option<String>)> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('#') else {
            continue;
        };
        let Some((id_str, after_colon)) = rest.split_once(':') else {
            continue;
        };
        let Ok(id) = id_str.trim().parse::<u32>() else {
            continue;
        };
        let after_colon = after_colon.trim();
        if after_colon.is_empty() {
            continue;
        }
        let name = after_colon
            .split('(')
            .next()
            .unwrap_or(after_colon)
            .split('[')
            .next()
            .unwrap_or(after_colon)
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }

        // Extract trailing `[591.44]`-style driver version bracket if present.
        let driver = after_colon
            .split('[')
            .filter_map(|seg| seg.split_once(']').map(|(val, _)| val.trim()))
            .filter(|val| !val.is_empty() && val.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .last()
            .map(ToString::to_string);

        return Some((id, name, driver));
    }
    None
}

fn parse_nvencc_features(text: &str) -> VendorEncFeatureFlags {
    let mut flags = VendorEncFeatureFlags::default();
    let mut current_codec = "";
    let mut in_decode = false;

    for line in text.lines() {
        let low = line.trim().to_ascii_lowercase();
        if low.starts_with("nvdec features") {
            in_decode = true;
            current_codec = "";
            continue;
        }
        if low.starts_with("nvenc features") {
            in_decode = false;
            continue;
        }

        if in_decode {
            if let Some((codec_part, formats_part)) = low.split_once(':') {
                let fmts = formats_part.trim();
                if fmts.is_empty() || fmts.contains("none") || fmts.contains("no") {
                    continue;
                }
                let has_10bit = fmts.contains("10bit");
                if codec_part.contains("h.264") || codec_part.contains("avc") {
                    flags.decode_h264 = true;
                } else if codec_part.contains("h.265") || codec_part.contains("hevc") {
                    flags.decode_hevc = true;
                    if has_10bit {
                        flags.decode_hevc_10bit = true;
                    }
                } else if codec_part.contains("av1") {
                    flags.decode_av1 = true;
                } else if codec_part.contains("vp9") {
                    flags.decode_vp9 = true;
                }
            }
            continue;
        }

        if low.starts_with("codec:") {
            if low.contains("h.264") || low.contains("avc") {
                current_codec = "h264";
                flags.h264 = true;
            } else if low.contains("h.265") || low.contains("hevc") {
                current_codec = "hevc";
                flags.hevc = true;
            } else if low.contains("av1") {
                current_codec = "av1";
                flags.av1 = true;
            } else {
                current_codec = "";
            }
            continue;
        }

        if current_codec == "hevc" && low.contains("10bit") && low.contains("yes") {
            flags.hevc_10bit = true;
        }
    }

    flags
}

fn parse_qsvencc_devices(text: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_ascii_lowercase();
        let Some(idx) = low.find("device #") else {
            continue;
        };
        let after = &trimmed[idx + "device #".len()..];
        let (id_str, rest) = if let Some((id_s, r)) = after.split_once(':') {
            (id_s, r)
        } else {
            (after, "")
        };
        let Ok(id) = id_str.trim().parse::<u32>() else {
            continue;
        };
        let raw_name = rest.split(" (").next().unwrap_or(rest).trim();
        let name = if raw_name.is_empty() {
            format!("Intel QuickSync Device #{id}")
        } else {
            raw_name.to_string()
        };
        out.push((id, name));
    }
    out
}

/// Parses `GPU: Intel Iris(R) Xe Graphics (96EU) 100-1300MHz [28W] (31.0.101.3222)`
/// from `QSVEncC64 -d 1 --check-features` output.
fn parse_qsvencc_gpu_line(text: &str) -> Option<(String, Option<String>)> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("GPU:") else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        let name = rest
            .split(" (")
            .next()
            .unwrap_or(rest)
            .split(" [")
            .next()
            .unwrap_or(rest)
            .trim()
            .replace("(R)", "")
            .replace("(TM)", "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if name.is_empty() {
            continue;
        }

        // Last parenthesized numeric dotted string is the Intel driver version.
        let driver = rest
            .rsplit('(')
            .filter_map(|seg| seg.split_once(')').map(|(inner, _)| inner.trim()))
            .find(|inner| {
                inner.contains('.') && inner.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            })
            .map(ToString::to_string);

        return Some((name, driver));
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QsvSection {
    Enc,
    Vpp,
    Decode,
}

fn parse_qsvencc_features(text: &str) -> VendorEncFeatureFlags {
    let mut flags = VendorEncFeatureFlags::default();
    let mut section = QsvSection::Enc;
    let mut current_codec = "";

    // Track Tiger Lake false-positive AV1 encode sections where driver reports
    // `Codec: AV1 PG/FF` with all AV1* feature flags set to `x`.
    let mut av1_header_seen = false;
    let mut av1_feature_rows_seen = false;
    let mut av1_feature_supported = false;

    // Column-aligned decode table headers: `(column_name, char_center_pos)`.
    let mut decode_headers: Vec<(String, f32)> = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_ascii_lowercase();

        if low.starts_with("supported vpp features") {
            section = QsvSection::Vpp;
            current_codec = "";
            continue;
        }
        if low.starts_with("supported decode features") {
            section = QsvSection::Decode;
            current_codec = "";
            decode_headers.clear();
            continue;
        }

        match section {
            QsvSection::Enc => {
                if low.starts_with("codec:") {
                    if low.contains("h.264") || low.contains("avc") {
                        current_codec = "h264";
                        flags.h264 = true;
                    } else if low.contains("h.265") || low.contains("hevc") {
                        current_codec = "hevc";
                        flags.hevc = true;
                    } else if low.contains("av1") {
                        current_codec = "av1";
                        av1_header_seen = true;
                    } else {
                        current_codec = "";
                    }
                    continue;
                }

                if current_codec == "hevc" && low.contains("10bit") {
                    let after = low.split_once("10bit").map(|(_, r)| r).unwrap_or(&low);
                    if after
                        .split_whitespace()
                        .any(|tok| tok == "o" || tok == "yes")
                    {
                        flags.hevc_10bit = true;
                    }
                } else if current_codec == "av1"
                    && (low.starts_with("av1bitstream")
                        || low.starts_with("av1resolution")
                        || low.starts_with("av1tile"))
                {
                    av1_feature_rows_seen = true;
                    if low
                        .split_whitespace()
                        .skip(1)
                        .any(|tok| tok == "o" || tok == "yes")
                    {
                        av1_feature_supported = true;
                    }
                }
            }
            QsvSection::Vpp => {}
            QsvSection::Decode => {
                if trimmed.is_empty() {
                    continue;
                }
                if decode_headers.is_empty() {
                    let tokens = tokenize_with_spans(line);
                    if tokens
                        .iter()
                        .any(|(tok, _, _)| tok.eq_ignore_ascii_case("h.264") || tok.eq_ignore_ascii_case("hevc"))
                    {
                        decode_headers = tokens
                            .into_iter()
                            .map(|(tok, start, len)| {
                                (tok.to_ascii_lowercase(), start as f32 + len as f32 / 2.0)
                            })
                            .collect();
                    }
                    continue;
                }

                if low.starts_with("yuv") {
                    for (tok, start, len) in tokenize_with_spans(line).into_iter().skip(1) {
                        let tok_low = tok.to_ascii_lowercase();
                        if !tok_low.contains("bit") {
                            continue;
                        }
                        let center = start as f32 + len as f32 / 2.0;
                        let Some((hdr, _)) = decode_headers
                            .iter()
                            .map(|(name, h_center)| (name, (h_center - center).abs()))
                            .filter(|(_, dist)| *dist <= 4.0)
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                        else {
                            continue;
                        };
                        let is_10bit_or_higher =
                            tok_low.contains("10bit") || tok_low.contains("12bit");
                        match hdr.as_str() {
                            "h.264" | "avc" => flags.decode_h264 = true,
                            "hevc" | "h.265" => {
                                flags.decode_hevc = true;
                                if is_10bit_or_higher {
                                    flags.decode_hevc_10bit = true;
                                }
                            }
                            "vp9" => flags.decode_vp9 = true,
                            "av1" => flags.decode_av1 = true,
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    if av1_header_seen {
        flags.av1 = if av1_feature_rows_seen {
            av1_feature_supported
        } else {
            true
        };
    }

    flags
}

fn tokenize_with_spans(line: &str) -> Vec<(&str, usize, usize)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i > start {
            out.push((&line[start..i], start, i - start));
        }
    }
    out
}

fn parse_vceencc_devices(text: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_ascii_lowercase();
        let Some(idx) = low.find("device #") else {
            continue;
        };
        let after = &trimmed[idx + "device #".len()..];
        let Some((id_str, rest)) = after.split_once(':') else {
            continue;
        };
        let Ok(id) = id_str.trim().parse::<u32>() else {
            continue;
        };
        let name = rest.split(" (").next().unwrap_or(rest).trim();
        if name.is_empty() {
            continue;
        }
        out.push((id, name.to_string()));
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VceSection {
    None,
    Encode(&'static str),
    Decode(&'static str),
}

fn classify_vce_codec(low: &str) -> Option<&'static str> {
    if low.contains("h.264") || low.contains("avc") {
        Some("h264")
    } else if low.contains("h.265") || low.contains("hevc") {
        Some("hevc")
    } else if low.contains("av1") {
        Some("av1")
    } else if low.contains("vp9") {
        Some("vp9")
    } else {
        None
    }
}

fn parse_vceencc_features(text: &str) -> VendorEncFeatureFlags {
    let mut flags = VendorEncFeatureFlags::default();
    let mut current_section = VceSection::None;
    let mut current_available = true;
    let mut current_10bit = false;

    let commit_section =
        |flags: &mut VendorEncFeatureFlags, sec: VceSection, available: bool, has_10bit: bool| {
            if !available {
                return;
            }
            match sec {
                VceSection::Encode("h264") => flags.h264 = true,
                VceSection::Encode("hevc") => {
                    flags.hevc = true;
                    if has_10bit {
                        flags.hevc_10bit = true;
                    }
                }
                VceSection::Encode("av1") => flags.av1 = true,
                VceSection::Decode("h264") => flags.decode_h264 = true,
                VceSection::Decode("hevc") => {
                    flags.decode_hevc = true;
                    if has_10bit {
                        flags.decode_hevc_10bit = true;
                    }
                }
                VceSection::Decode("av1") => flags.decode_av1 = true,
                VceSection::Decode("vp9") => flags.decode_vp9 = true,
                _ => {}
            }
        };

    for line in text.lines() {
        let low = line.trim().to_ascii_lowercase();
        if low.ends_with("encode features") {
            commit_section(&mut flags, current_section, current_available, current_10bit);
            current_available = true;
            current_10bit = false;
            current_section = classify_vce_codec(&low)
                .map(VceSection::Encode)
                .unwrap_or(VceSection::None);
            continue;
        }
        if low.ends_with("decode features") {
            commit_section(&mut flags, current_section, current_available, current_10bit);
            current_available = true;
            current_10bit = false;
            current_section = classify_vce_codec(&low)
                .map(VceSection::Decode)
                .unwrap_or(VceSection::None);
            continue;
        }
        if low.ends_with("filter features") || low.starts_with("decode features:") {
            commit_section(&mut flags, current_section, current_available, current_10bit);
            current_section = VceSection::None;
            current_available = true;
            current_10bit = false;
            continue;
        }

        if current_section == VceSection::None {
            continue;
        }

        if (low.starts_with("available:") && low.contains("no"))
            || (low.starts_with("acceleration:") && low.contains("none"))
            || low.contains("not supported")
        {
            current_available = false;
        }

        if (low.contains("10bit") && low.contains("yes"))
            || (low.contains("max profile") && low.contains("main10"))
            || low.contains("p010")
        {
            current_10bit = true;
        }
    }
    commit_section(&mut flags, current_section, current_available, current_10bit);

    flags
}

async fn probe_ffmpeg_hw_caps(ffmpeg_bin: &Path) -> FfmpegHwCaps {
    let (hw_res, enc_res) = tokio::join!(
        run_text_cmd(ffmpeg_bin, &["-hide_banner", "-hwaccels"]),
        run_text_cmd(ffmpeg_bin, &["-hide_banner", "-encoders"])
    );

    let mut caps = FfmpegHwCaps::default();
    if let Ok(hw_text) = hw_res {
        for line in hw_text.lines() {
            match line.trim().to_ascii_lowercase().as_str() {
                "cuda" => caps.cuda_hwaccel = true,
                "qsv" => caps.qsv_hwaccel = true,
                "amf" => caps.amf_hwaccel = true,
                "d3d11va" => caps.d3d11va_hwaccel = true,
                _ => {}
            }
        }
    }

    if let Ok(enc_text) = enc_res {
        caps.h264_nvenc = enc_text.contains("h264_nvenc");
        caps.hevc_nvenc = enc_text.contains("hevc_nvenc");
        caps.h264_qsv = enc_text.contains("h264_qsv");
        caps.hevc_qsv = enc_text.contains("hevc_qsv");
        caps.h264_amf = enc_text.contains("h264_amf");
        caps.hevc_amf = enc_text.contains("hevc_amf");
    }

    caps
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FfmpegNvencProbeResult {
    Available,
    IncompatibleDriver {
        required_api: Option<String>,
        found_api: Option<String>,
        min_driver: Option<String>,
        raw_detail: String,
    },
    Unavailable(String),
    TimedOut,
}

async fn probe_ffmpeg_nvenc_runtime(ffmpeg_bin: &Path) -> FfmpegNvencProbeResult {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=256x256:d=0.04:r=25",
        "-frames:v",
        "1",
        "-c:v",
        "h264_nvenc",
        "-f",
        "null",
        "-",
    ])
    .stdin(std::process::Stdio::null());

    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = match tokio::time::timeout(Duration::from_secs(DEFAULT_CMD_TIMEOUT_SECS), cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return FfmpegNvencProbeResult::Unavailable(e.to_string()),
        Err(_) => return FfmpegNvencProbeResult::TimedOut,
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");
    parse_ffmpeg_nvenc_probe_output(output.status.success(), &combined)
}

fn parse_token_after<'a>(text: &'a str, needle: &str) -> Option<String> {
    let low = text.to_ascii_lowercase();
    let idx = low.find(needle)?;
    let after = text[idx + needle.len()..].trim_start();
    let token = after
        .split_whitespace()
        .next()?
        .trim_end_matches(|c: char| matches!(c, ',' | ';' | '.' | ')'));
    (!token.is_empty()).then(|| token.to_string())
}

fn parse_ffmpeg_nvenc_probe_output(success: bool, text: &str) -> FfmpegNvencProbeResult {
    if success {
        return FfmpegNvencProbeResult::Available;
    }

    let mut is_incompatible = false;
    let mut required_api = None;
    let mut found_api = None;
    let mut min_driver = None;
    let mut api_line: Option<String> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if low.contains("driver does not support the required nvenc api version") {
            is_incompatible = true;
            if api_line.is_none() {
                api_line = Some(trimmed.to_string());
            }
            if required_api.is_none() {
                required_api = parse_token_after(trimmed, "required:");
            }
            if found_api.is_none() {
                found_api = parse_token_after(trimmed, "found:");
            }
        }
        if low.contains("minimum required nvidia driver for nvenc") {
            is_incompatible = true;
            if api_line.is_none() {
                api_line = Some(trimmed.to_string());
            }
            if min_driver.is_none() {
                min_driver = parse_token_after(trimmed, "for nvenc is ");
            }
        }
    }

    if is_incompatible {
        return FfmpegNvencProbeResult::IncompatibleDriver {
            required_api,
            found_api,
            min_driver,
            raw_detail: api_line.unwrap_or_else(|| "incompatible NVIDIA driver for NVENC".into()),
        };
    }

    let preferred = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .find(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("nvenc")
                || low.contains("nvcuda")
                || low.contains("cuda")
                || low.contains("no nvenc")
                || low.contains("cannot load")
                || low.contains("error")
        })
        .or_else(|| text.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("unknown error");

    FfmpegNvencProbeResult::Unavailable(preferred.to_string())
}

fn format_ffmpeg_nvenc_error(
    result: &FfmpegNvencProbeResult,
    detected_driver: Option<&str>,
    nvencc_available: bool,
) -> Option<String> {
    let advice = if nvencc_available {
        "Use NVEncC64 or update your NVIDIA driver."
    } else {
        "Update your NVIDIA driver."
    };

    match result {
        FfmpegNvencProbeResult::Available | FfmpegNvencProbeResult::TimedOut => None,
        FfmpegNvencProbeResult::IncompatibleDriver {
            required_api,
            found_api,
            min_driver,
            raw_detail,
        } => {
            let req_part = match (required_api.as_deref(), min_driver.as_deref()) {
                (Some(api), Some(drv)) => {
                    format!("FFmpeg NVENC requires NVENC API {api} (NVIDIA driver >= {drv})")
                }
                (Some(api), None) => format!("FFmpeg NVENC requires NVENC API {api}"),
                (None, Some(drv)) => format!("FFmpeg NVENC requires NVIDIA driver >= {drv}"),
                (None, None) => format!("FFmpeg NVENC is incompatible with your driver ({raw_detail})"),
            };
            let cur_part = match (detected_driver, found_api.as_deref()) {
                (Some(drv), Some(api)) => format!("installed driver {drv} supports API {api}"),
                (Some(drv), None) => format!("installed driver is {drv}"),
                (None, Some(api)) => format!("installed driver supports API {api}"),
                (None, None) => String::new(),
            };
            if cur_part.is_empty() {
                Some(format!("{req_part}. {advice}"))
            } else {
                Some(format!("{req_part}; {cur_part}. {advice}"))
            }
        }
        FfmpegNvencProbeResult::Unavailable(detail) => {
            let u_advice = if nvencc_available {
                "Use NVEncC64 or check your NVIDIA driver."
            } else {
                "Check your NVIDIA driver."
            };
            Some(format!("FFmpeg NVENC initialization failed ({detail}). {u_advice}"))
        }
    }
}

async fn probe_nvidia_smi() -> Result<(Option<String>, Vec<(u32, String, Option<u32>)>), String> {
    let text = run_text_cmd(
        Path::new("nvidia-smi"),
        &[
            "--query-gpu=index,name,driver_version,memory.total",
            "--format=csv,noheader,nounits",
        ],
    )
    .await?;

    let mut driver_version = None;
    let mut gpus = Vec::new();

    for line in text.lines() {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 4 {
            continue;
        }
        let Ok(id) = cols[0].parse::<u32>() else {
            continue;
        };
        let name = cols[1].to_string();
        if driver_version.is_none() && !cols[2].is_empty() {
            driver_version = Some(cols[2].to_string());
        }
        let vram = cols[3].parse::<u32>().ok();
        gpus.push((id, name, vram));
    }

    Ok((driver_version, gpus))
}

async fn run_text_cmd(bin: &Path, args: &[&str]) -> Result<String, String> {
    run_text_cmd_with_tool_timeout(bin, args, None, DEFAULT_CMD_TIMEOUT_SECS).await
}

async fn run_text_cmd_with_tool_timeout(
    bin: &Path,
    args: &[&str],
    tool_env: Option<(ToolKind, Option<&Path>)>,
    timeout_secs: u64,
) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    if let Some((tool, ffmpeg_hint)) = tool_env {
        crate::toolchain::apply_tool_runtime_env(&mut cmd, tool, bin, ffmpeg_hint);
    }

    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| "timeout".to_string())?
        .map_err(|e| e.to_string())?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");

    if !output.status.success() && combined.trim().is_empty() {
        return Err(format!("exit code {:?}", output.status.code()));
    }

    Ok(combined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_qsvencc_devices_and_features() {
        let devs_out = "\
Device #1: Intel Arc A770 Graphics
Device #2: Intel UHD Graphics 770
";
        let devs = parse_qsvencc_devices(devs_out);
        assert_eq!(
            devs,
            vec![
                (1, "Intel Arc A770 Graphics".to_string()),
                (2, "Intel UHD Graphics 770".to_string()),
            ]
        );

        let feats_out = "\
Codec: H.264/AVC FF
10bit depth     x x x x x
Codec: H.265/HEVC FF
10bit depth     o o o o o
Codec: AV1 FF
10bit depth     o o o o o
";
        let flags = parse_qsvencc_features(feats_out);
        assert!(flags.h264);
        assert!(flags.hevc);
        assert!(flags.hevc_10bit);
        assert!(flags.av1);
    }

    #[test]
    fn parses_tiger_lake_iris_xe_features_without_av1_encode_false_positive() {
        let text = "\
GPU: Intel Iris(R) Xe Graphics (96EU) 100-1300MHz [28W] (31.0.101.3222)
Codec: H.264/AVC PG
10bit depth   x     x     x
Codec: H.265/HEVC FF
10bit depth   o     o     o
Codec: AV1 FF
RC mode       o     o     o
10bit depth   o     o     o
AV1BITSTREAM  x     x     x
AV1RESOLUTION x     x     x
AV1TILE       x     x     x
VIDEO_SIGNAL  x     x     x

Supported Vpp features:
Resize                o o

Supported Decode features:

        H.264  HEVC   MPEG2  VP8    VP9    AV1    VVC    
yuv420  8bit  10bit   8bit         10bit  10bit        
yuv422        10bit                                    
yuv444        12bit                12bit  12bit        
";
        let gpu = parse_qsvencc_gpu_line(text).expect("Expected GPU line");
        assert_eq!(gpu.0, "Intel Iris Xe Graphics");
        assert_eq!(gpu.1.as_deref(), Some("31.0.101.3222"));

        let flags = parse_qsvencc_features(text);
        assert!(flags.h264);
        assert!(flags.hevc);
        assert!(flags.hevc_10bit);
        assert!(!flags.av1, "Tiger Lake AV1 encode must be false when AV1* flags are all x");
        assert!(flags.decode_h264);
        assert!(flags.decode_hevc);
        assert!(flags.decode_hevc_10bit);
        assert!(flags.decode_vp9);
        assert!(flags.decode_av1);
    }

    #[test]
    fn parses_intel_arc_av1_encode_when_av1_flags_are_supported() {
        let text = "\
Codec: AV1 FF
AV1BITSTREAM  o     o     o
AV1RESOLUTION o     o     o
AV1TILE       o     o     o
";
        let flags = parse_qsvencc_features(text);
        assert!(flags.av1);
    }

    #[test]
    fn parses_nvencc_header_and_nvdec_features() {
        let rtx2060_out = "\
#0: NVIDIA GeForce RTX 2060 (1920 cores, 1560 MHz)[PCIe3x16][591.44]
NVEnc features
Codec: H.264/AVC
10bit depth               no
Codec: H.265/HEVC
10bit depth               yes

NVDec features
  H.264/AVC:  nv12, yv12
  H.265/HEVC: nv12, yv12, yv12(10bit), yv12(12bit)
  VP9:        nv12, yv12, yv12(10bit)
";
        let hdr = parse_nvencc_feature_device_header(rtx2060_out).expect("header");
        assert_eq!(hdr.0, 0);
        assert_eq!(hdr.1, "NVIDIA GeForce RTX 2060");
        assert_eq!(hdr.2.as_deref(), Some("591.44"));

        let f2060 = parse_nvencc_features(rtx2060_out);
        assert!(f2060.h264);
        assert!(f2060.hevc);
        assert!(f2060.hevc_10bit);
        assert!(!f2060.av1);
        assert!(f2060.decode_h264);
        assert!(f2060.decode_hevc);
        assert!(f2060.decode_hevc_10bit);
        assert!(f2060.decode_vp9);
        assert!(!f2060.decode_av1);

        let rtx4060_out = "\
NVDec features
  AV1:        nv12, yv12, yv12(10bit)
";
        let f4060 = parse_nvencc_features(rtx4060_out);
        assert!(f4060.decode_av1);
    }

    #[test]
    fn parses_vceencc_devices_and_encode_only_features() {
        let devs_out = "\
device #0: AMD Radeon RX 7800 XT
device #1: AMD Radeon(TM) Graphics (/dev/dri/renderD129)
";
        let devs = parse_vceencc_devices(devs_out);
        assert_eq!(
            devs,
            vec![
                (0, "AMD Radeon RX 7800 XT".to_string()),
                (1, "AMD Radeon(TM) Graphics".to_string()),
            ]
        );

        let feats_out = "\
device #0: AMD Radeon RX 7800 XT
H.264/AVC encode features
10bit depth:     no
acceleration:    Hardware-accelerated
max profile:     High
HEVC encode features
10bit depth:     yes
acceleration:    Hardware-accelerated
max profile:     Main10
AV1 encode features
available:       no
Decode features:
AV1 decode features
acceleration:    Hardware-accelerated
";
        let flags = parse_vceencc_features(feats_out);
        assert!(flags.h264);
        assert!(flags.hevc);
        assert!(flags.hevc_10bit);
        // AV1 encode was unavailable; AV1 decode section must not flip encode flag.
        assert!(!flags.av1);
        assert!(flags.decode_av1);
    }

    #[test]
    fn sorts_discrete_gpus_before_integrated_gpus() {
        let mut gpus = vec![
            GpuDeviceInfo {
                device_id: 1,
                vendor: GpuVendor::Intel,
                name: "Intel(R) Iris(R) Xe Graphics".into(),
                vram_mb: Some(1024),
                driver_version: None,
                supports_h264: true,
                supports_hevc: true,
                supports_hevc_10bit: true,
                supports_av1: false,
                supports_dynamic_hdr_encode: true,
                supports_h264_decode: true,
                supports_hevc_decode: true,
                supports_hevc_10bit_decode: true,
                supports_av1_decode: true,
                supports_vp9_decode: true,
                is_integrated: true,
            },
            GpuDeviceInfo {
                device_id: 0,
                vendor: GpuVendor::Nvidia,
                name: "NVIDIA GeForce RTX 2060".into(),
                vram_mb: Some(6144),
                driver_version: None,
                supports_h264: true,
                supports_hevc: true,
                supports_hevc_10bit: true,
                supports_av1: false,
                supports_dynamic_hdr_encode: true,
                supports_h264_decode: true,
                supports_hevc_decode: true,
                supports_hevc_10bit_decode: true,
                supports_av1_decode: false,
                supports_vp9_decode: true,
                is_integrated: false,
            },
            GpuDeviceInfo {
                device_id: 2,
                vendor: GpuVendor::Intel,
                name: "Intel Arc A770 Graphics".into(),
                vram_mb: Some(16384),
                driver_version: None,
                supports_h264: true,
                supports_hevc: true,
                supports_hevc_10bit: true,
                supports_av1: true,
                supports_dynamic_hdr_encode: true,
                supports_h264_decode: true,
                supports_hevc_decode: true,
                supports_hevc_10bit_decode: true,
                supports_av1_decode: true,
                supports_vp9_decode: true,
                is_integrated: false,
            },
        ];

        sort_gpus_discrete_first(&mut gpus);
        assert_eq!(gpus[0].name, "Intel Arc A770 Graphics");
        assert_eq!(gpus[1].name, "NVIDIA GeForce RTX 2060");
        assert_eq!(gpus[2].name, "Intel(R) Iris(R) Xe Graphics");
    }

    #[test]
    fn hardware_cache_hits_and_invalidates_on_fingerprint_change() {
        let dir = std::env::temp_dir().join(format!(
            "nexmux_hw_cache_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let cache_file = dir.join("hardware_cache.json");
        let fp = HardwareFingerprint {
            cache_version: HARDWARE_CACHE_VERSION,
            adapters: vec![AdapterFingerprint {
                name: "NVIDIA GeForce RTX 2060".into(),
                provider: Some("NVIDIA".into()),
                driver_version: Some("32.0.15.9144".into()),
                vram_mb: Some(6144),
                matching_device_id: Some("pci\\ven_10de&dev_1f15".into()),
            }],
            tools: vec![],
        };
        let caps = HardwareCapabilities {
            cuda_available: true,
            recommended_max_gpu_jobs: 1,
            ..Default::default()
        };
        save_hardware_cache(
            &cache_file,
            &HardwareCacheFile {
                fingerprint: fp.clone(),
                capabilities: caps,
            },
        );

        let hit = load_hardware_cache(Some(&cache_file), &fp);
        assert!(hit.is_some());
        assert!(hit.unwrap().cuda_available);

        let mut changed_fp = fp;
        changed_fp.adapters[0].driver_version = Some("32.0.16.0000".into());
        assert!(load_hardware_cache(Some(&cache_file), &changed_fp).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_ffmpeg_nvenc_runtime_probe_outputs() {
        assert_eq!(
            parse_ffmpeg_nvenc_probe_output(true, ""),
            FfmpegNvencProbeResult::Available
        );
        assert_eq!(format_ffmpeg_nvenc_error(&FfmpegNvencProbeResult::Available, Some("610.00"), true), None);

        let mismatch_stderr = "\
[h264_nvenc @ 0000024fea808a80] Driver does not support the required nvenc API version. Required: 13.1 Found: 13.0
[h264_nvenc @ 0000024fea808a80] The minimum required Nvidia driver for nvenc is 610.00 or newer
[vost#0:0/h264_nvenc @ 0000024fea808240] Error while opening encoder - maybe incorrect parameters such as bit_rate, rate, width or height.
";
        let parsed = parse_ffmpeg_nvenc_probe_output(false, mismatch_stderr);
        match &parsed {
            FfmpegNvencProbeResult::IncompatibleDriver {
                required_api,
                found_api,
                min_driver,
                ..
            } => {
                assert_eq!(required_api.as_deref(), Some("13.1"));
                assert_eq!(found_api.as_deref(), Some("13.0"));
                assert_eq!(min_driver.as_deref(), Some("610.00"));
            }
            other => panic!("expected IncompatibleDriver, got {other:?}"),
        }
        let msg_with_nvencc = format_ffmpeg_nvenc_error(&parsed, Some("591.44"), true).unwrap();
        assert_eq!(
            msg_with_nvencc,
            "FFmpeg NVENC requires NVENC API 13.1 (NVIDIA driver >= 610.00); installed driver 591.44 supports API 13.0. Use NVEncC64 or update your NVIDIA driver."
        );
        let msg_without_nvencc = format_ffmpeg_nvenc_error(&parsed, Some("591.44"), false).unwrap();
        assert!(!msg_without_nvencc.contains("NVEncC64"));
        assert!(msg_without_nvencc.contains("Update your NVIDIA driver."));

        let generic = parse_ffmpeg_nvenc_probe_output(
            false,
            "[h264_nvenc @ 0000] Cannot load nvcuda.dll\nConversion failed!\n",
        );
        assert!(matches!(generic, FfmpegNvencProbeResult::Unavailable(ref d) if d.contains("nvcuda.dll")));
        let generic_msg = format_ffmpeg_nvenc_error(&generic, None, true).unwrap();
        assert!(generic_msg.contains("nvcuda.dll"));
        assert!(generic_msg.contains("NVEncC64"));
    }

    #[test]
    fn estimates_max_supported_gpu_jobs_by_driver_and_vram() {
        let none = HardwareCapabilities::default();
        assert_eq!(estimate_max_supported_gpu_jobs(&none), 0);

        let rtx_2060 = GpuDeviceInfo {
            device_id: 0,
            vendor: GpuVendor::Nvidia,
            name: "NVIDIA GeForce RTX 2060".into(),
            vram_mb: Some(6144),
            driver_version: Some("591.44".into()),
            supports_h264: true,
            supports_hevc: true,
            supports_hevc_10bit: true,
            supports_av1: false,
            supports_dynamic_hdr_encode: true,
            supports_h264_decode: true,
            supports_hevc_decode: true,
            supports_hevc_10bit_decode: true,
            supports_av1_decode: false,
            supports_vp9_decode: true,
            is_integrated: false,
        };
        let caps_2060 = HardwareCapabilities {
            nvenc_available: true,
            gpus: vec![rtx_2060.clone()],
            ..Default::default()
        };
        assert_eq!(estimate_max_supported_gpu_jobs(&caps_2060), 6);

        let iris_xe = GpuDeviceInfo {
            device_id: 1,
            vendor: GpuVendor::Intel,
            name: "Intel Iris Xe Graphics".into(),
            vram_mb: Some(1024),
            driver_version: Some("31.0.101.3222".into()),
            supports_h264: true,
            supports_hevc: true,
            supports_hevc_10bit: true,
            supports_av1: false,
            supports_dynamic_hdr_encode: false,
            supports_h264_decode: true,
            supports_hevc_decode: true,
            supports_hevc_10bit_decode: true,
            supports_av1_decode: true,
            supports_vp9_decode: true,
            is_integrated: true,
        };
        let caps_hybrid = HardwareCapabilities {
            nvenc_available: true,
            qsv_available: true,
            gpus: vec![rtx_2060.clone(), iris_xe],
            ..Default::default()
        };
        assert_eq!(estimate_max_supported_gpu_jobs(&caps_hybrid), 10);

        let mut old_driver = rtx_2060;
        old_driver.driver_version = Some("520.00".into());
        let caps_old = HardwareCapabilities {
            nvenc_available: true,
            gpus: vec![old_driver],
            ..Default::default()
        };
        assert_eq!(estimate_max_supported_gpu_jobs(&caps_old), 3);

        let rtx_4090 = GpuDeviceInfo {
            device_id: 0,
            vendor: GpuVendor::Nvidia,
            name: "NVIDIA GeForce RTX 4090".into(),
            vram_mb: Some(24576),
            driver_version: Some("560.70".into()),
            supports_h264: true,
            supports_hevc: true,
            supports_hevc_10bit: true,
            supports_av1: true,
            supports_dynamic_hdr_encode: true,
            supports_h264_decode: true,
            supports_hevc_decode: true,
            supports_hevc_10bit_decode: true,
            supports_av1_decode: true,
            supports_vp9_decode: true,
            is_integrated: false,
        };
        let caps_4090 = HardwareCapabilities {
            nvenc_available: true,
            gpus: vec![rtx_4090],
            ..Default::default()
        };
        assert_eq!(estimate_max_supported_gpu_jobs(&caps_4090), 8);
    }
}
