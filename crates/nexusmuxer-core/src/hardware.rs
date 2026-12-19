use nexusmuxer_protocol::{GpuDeviceInfo, GpuVendor, HardwareCapabilities, ToolKind};
use nexusmuxer_win32::Win32DisplayAdapter;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tracing::debug;

pub struct HardwareProber {
    tool_paths: HashMap<ToolKind, PathBuf>,
}

impl HardwareProber {
    pub fn new(tool_paths: HashMap<ToolKind, PathBuf>) -> Self {
        Self { tool_paths }
    }

    /// Probes NVIDIA (CUDA/NVENC/NVEncC), Intel Arc/QuickSync (QSV/QSVEncC),
    /// AMD Radeon/VCN (AMF/VCEEncC), FFmpeg hwaccels, and Windows display adapters in parallel.
    pub async fn probe(&self) -> HardwareCapabilities {
        let nvencc_bin = self.tool_paths.get(&ToolKind::NvEncC).cloned();
        let qsvencc_bin = self.tool_paths.get(&ToolKind::QsvEncC).cloned();
        let vceencc_bin = self.tool_paths.get(&ToolKind::VceEncC).cloned();
        let ffmpeg_bin = self.tool_paths.get(&ToolKind::Ffmpeg).cloned();

        let (nvencc_devs, nvencc_feats, qsvencc_devs, vceencc_devs, ff_caps, smi_info, adapters) =
            tokio::join!(
                async {
                    match &nvencc_bin {
                        Some(bin) => {
                            run_text_cmd_with_tool(
                                bin,
                                &["--check-device"],
                                Some((ToolKind::NvEncC, ffmpeg_bin.as_deref())),
                            )
                            .await
                        }
                        None => Err("NVEncC64.exe not found".into()),
                    }
                },
                async {
                    match &nvencc_bin {
                        Some(bin) => {
                            run_text_cmd_with_tool(
                                bin,
                                &["--check-features"],
                                Some((ToolKind::NvEncC, ffmpeg_bin.as_deref())),
                            )
                            .await
                        }
                        None => Err("NVEncC64.exe not found".into()),
                    }
                },
                async {
                    match &qsvencc_bin {
                        Some(bin) => {
                            run_text_cmd_with_tool(
                                bin,
                                &["--check-device"],
                                Some((ToolKind::QsvEncC, ffmpeg_bin.as_deref())),
                            )
                            .await
                        }
                        None => Err("QSVEncC64.exe not found".into()),
                    }
                },
                async {
                    match &vceencc_bin {
                        Some(bin) => {
                            run_text_cmd_with_tool(
                                bin,
                                &["--check-device"],
                                Some((ToolKind::VceEncC, ffmpeg_bin.as_deref())),
                            )
                            .await
                        }
                        None => Err("VCEEncC64.exe not found".into()),
                    }
                },
                async {
                    match &ffmpeg_bin {
                        Some(bin) => probe_ffmpeg_hw_caps(bin).await,
                        None => FfmpegHwCaps::default(),
                    }
                },
                probe_nvidia_smi(),
                async {
                    tokio::task::spawn_blocking(nexusmuxer_win32::enumerate_display_adapters)
                        .await
                        .unwrap_or_default()
                }
            );

        let mut caps = HardwareCapabilities::default();
        caps.ffmpeg_cuda_hwaccel = ff_caps.cuda_hwaccel;
        caps.ffmpeg_qsv_hwaccel = ff_caps.qsv_hwaccel;
        caps.ffmpeg_amf_hwaccel = ff_caps.amf_hwaccel;
        caps.ffmpeg_d3d11va_hwaccel = ff_caps.d3d11va_hwaccel;

        let registry_has_nvidia = adapters
            .iter()
            .any(|a| classify_adapter_vendor(a) == Some(GpuVendor::Nvidia));
        let registry_has_intel = adapters
            .iter()
            .any(|a| classify_adapter_vendor(a) == Some(GpuVendor::Intel));
        let registry_has_amd = adapters
            .iter()
            .any(|a| classify_adapter_vendor(a) == Some(GpuVendor::Amd));

        let mut all_gpus: Vec<GpuDeviceInfo> = Vec::new();

        // ------------------------------------------------------------------
        // 1. NVIDIA (nvidia-smi + NVEncC64 + FFmpeg *_nvenc)
        // ------------------------------------------------------------------
        let mut nvidia_gpus: HashMap<u32, GpuDeviceInfo> = HashMap::new();
        let nvencc_features = match &nvencc_feats {
            Ok(text) => Some(parse_nvencc_features(text)),
            Err(e) => {
                debug!("NVEncC --check-features unavailable: {e}");
                None
            }
        };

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
                        supports_av1: ff_caps.av1_nvenc,
                        supports_dynamic_hdr_encode: false,
                    },
                );
            }
        }

        match nvencc_devs {
            Ok(text) => {
                let parsed = parse_nvencc_devices(&text);
                if !parsed.is_empty() {
                    caps.nvencc_available = true;
                    caps.cuda_available = true;
                    caps.nvenc_available = true;
                    caps.nvdec_available = true;

                    for (id, name, vram_mb) in parsed {
                        let entry = nvidia_gpus.entry(id).or_insert_with(|| GpuDeviceInfo {
                            device_id: id,
                            vendor: GpuVendor::Nvidia,
                            name: name.clone(),
                            vram_mb,
                            driver_version: caps.driver_version.clone(),
                            supports_h264: false,
                            supports_hevc: false,
                            supports_hevc_10bit: false,
                            supports_av1: false,
                            supports_dynamic_hdr_encode: false,
                        });
                        if entry.vram_mb.is_none() {
                            entry.vram_mb = vram_mb;
                        }
                    }
                } else if registry_has_nvidia {
                    caps.warnings
                        .push("NVEncC found, but no compatible NVIDIA GPU was detected.".into());
                }
            }
            Err(e) => {
                if nvencc_bin.is_some() && registry_has_nvidia {
                    caps.warnings.push(format!("NVEncC check-device: {e}"));
                } else if nvencc_bin.is_none() && (!nvidia_gpus.is_empty() || registry_has_nvidia) {
                    caps.warnings
                        .push("NVIDIA GPU detected, but NVEncC64.exe not found in tools\\nvencc.".into());
                }
            }
        }

        // Enrich NVIDIA GPUs with registry metadata if nvidia-smi didn't provide it
        for gpu in nvidia_gpus.values_mut() {
            if let Some(reg) = match_registry_adapter(&adapters, GpuVendor::Nvidia, &gpu.name) {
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
        }

        if let Some(feat) = nvencc_features {
            for gpu in nvidia_gpus.values_mut() {
                gpu.supports_h264 = feat.h264;
                gpu.supports_hevc = feat.hevc;
                gpu.supports_hevc_10bit = feat.hevc_10bit;
                gpu.supports_av1 = feat.av1;
                gpu.supports_dynamic_hdr_encode = feat.hevc_10bit || feat.av1;
            }
        }

        if !nvidia_gpus.is_empty() && !caps.cuda_available {
            caps.cuda_available = ff_caps.cuda_hwaccel;
            caps.nvdec_available = ff_caps.cuda_hwaccel;
            caps.nvenc_available = ff_caps.hevc_nvenc || ff_caps.h264_nvenc;
        }
        all_gpus.extend(nvidia_gpus.into_values());

        // ------------------------------------------------------------------
        // 2. Intel Arc / QuickSync (QSVEncC64 + FFmpeg *_qsv)
        // ------------------------------------------------------------------
        let mut intel_gpus: Vec<GpuDeviceInfo> = Vec::new();
        match qsvencc_devs {
            Ok(text) => {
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
                                    match run_text_cmd_with_tool(
                                        &bin,
                                        &["-d", &id_arg, "--check-features"],
                                        Some((ToolKind::QsvEncC, ff_owned.as_deref())),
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
                        let reg = match_registry_adapter(&adapters, GpuVendor::Intel, &name);
                        let drv = reg.and_then(|r| r.driver_version.clone());
                        if caps.intel_driver_version.is_none() {
                            caps.intel_driver_version = drv.clone();
                        }
                        let vram_mb = reg.and_then(|r| r.vram_mb);
                        let (h264, hevc, hevc_10bit, av1, dyn_hdr) = match feat_opt {
                            Some(f) => (
                                f.h264,
                                f.hevc,
                                f.hevc_10bit,
                                f.av1,
                                f.hevc_10bit || f.av1,
                            ),
                            None => (
                                ff_caps.h264_qsv,
                                ff_caps.hevc_qsv,
                                false,
                                ff_caps.av1_qsv,
                                false,
                            ),
                        };
                        intel_gpus.push(GpuDeviceInfo {
                            device_id: id,
                            vendor: GpuVendor::Intel,
                            name,
                            vram_mb,
                            driver_version: drv,
                            supports_h264: h264,
                            supports_hevc: hevc,
                            supports_hevc_10bit: hevc_10bit,
                            supports_av1: av1,
                            supports_dynamic_hdr_encode: dyn_hdr,
                        });
                    }
                } else if registry_has_intel {
                    debug!("QSVEncC found, but no compatible Intel QuickSync GPU was detected.");
                }
            }
            Err(e) => {
                if qsvencc_bin.is_some() && registry_has_intel {
                    caps.warnings.push(format!("QSVEncC check-device: {e}"));
                } else if qsvencc_bin.is_none()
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
                        intel_gpus.push(GpuDeviceInfo {
                            device_id: (idx as u32) + 1,
                            vendor: GpuVendor::Intel,
                            name: reg.name.clone(),
                            vram_mb: reg.vram_mb,
                            driver_version: reg.driver_version.clone(),
                            supports_h264: ff_caps.h264_qsv,
                            supports_hevc: ff_caps.hevc_qsv,
                            supports_hevc_10bit: ff_caps.hevc_qsv,
                            supports_av1: ff_caps.av1_qsv,
                            supports_dynamic_hdr_encode: false,
                        });
                    }
                    caps.warnings.push(
                        "Intel GPU detected, but QSVEncC64.exe not found in tools\\qsvencc."
                            .into(),
                    );
                }
            }
        }
        all_gpus.extend(intel_gpus);

        // ------------------------------------------------------------------
        // 3. AMD Radeon / VCN (VCEEncC64 + FFmpeg *_amf)
        // ------------------------------------------------------------------
        let mut amd_gpus: Vec<GpuDeviceInfo> = Vec::new();
        match vceencc_devs {
            Ok(text) => {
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
                                    match run_text_cmd_with_tool(
                                        &bin,
                                        &["--check-features", &id_arg],
                                        Some((ToolKind::VceEncC, ff_owned.as_deref())),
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
                        let reg = match_registry_adapter(&adapters, GpuVendor::Amd, &name);
                        let drv = reg.and_then(|r| r.driver_version.clone());
                        if caps.amd_driver_version.is_none() {
                            caps.amd_driver_version = drv.clone();
                        }
                        let vram_mb = reg.and_then(|r| r.vram_mb);
                        let (h264, hevc, hevc_10bit, av1, dyn_hdr) = match feat_opt {
                            Some(f) => (
                                f.h264,
                                f.hevc,
                                f.hevc_10bit,
                                f.av1,
                                f.hevc_10bit || f.av1,
                            ),
                            None => (
                                ff_caps.h264_amf,
                                ff_caps.hevc_amf,
                                false,
                                ff_caps.av1_amf,
                                false,
                            ),
                        };
                        amd_gpus.push(GpuDeviceInfo {
                            device_id: id,
                            vendor: GpuVendor::Amd,
                            name,
                            vram_mb,
                            driver_version: drv,
                            supports_h264: h264,
                            supports_hevc: hevc,
                            supports_hevc_10bit: hevc_10bit,
                            supports_av1: av1,
                            supports_dynamic_hdr_encode: dyn_hdr,
                        });
                    }
                } else if registry_has_amd {
                    debug!("VCEEncC found, but no compatible AMD GPU was detected.");
                }
            }
            Err(e) => {
                if vceencc_bin.is_some() && registry_has_amd {
                    caps.warnings.push(format!("VCEEncC check-device: {e}"));
                } else if vceencc_bin.is_none()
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
                        amd_gpus.push(GpuDeviceInfo {
                            device_id: idx as u32,
                            vendor: GpuVendor::Amd,
                            name: reg.name.clone(),
                            vram_mb: reg.vram_mb,
                            driver_version: reg.driver_version.clone(),
                            supports_h264: ff_caps.h264_amf,
                            supports_hevc: ff_caps.hevc_amf,
                            supports_hevc_10bit: ff_caps.hevc_amf,
                            supports_av1: ff_caps.av1_amf,
                            supports_dynamic_hdr_encode: false,
                        });
                    }
                    caps.warnings.push(
                        "AMD GPU detected, but VCEEncC64.exe not found in tools\\vceencc."
                            .into(),
                    );
                }
            }
        }
        all_gpus.extend(amd_gpus);

        sort_gpus_discrete_first(&mut all_gpus);

        if all_gpus.is_empty() && nvencc_bin.is_none() && qsvencc_bin.is_none() && vceencc_bin.is_none()
        {
            caps.warnings.push(
                "No standalone GPU encoder found (NVEncC64 / QSVEncC64 / VCEEncC64).".into(),
            );
        }

        let max_vram = all_gpus.iter().filter_map(|g| g.vram_mb).max().unwrap_or(0);
        caps.gpus = all_gpus;

        caps.recommended_max_gpu_jobs = if !caps.has_any_gpu() {
            0
        } else if caps.gpus.len() >= 2 || max_vram >= 8192 {
            2
        } else {
            1
        };

        caps
    }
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
    av1_nvenc: bool,
    h264_qsv: bool,
    hevc_qsv: bool,
    av1_qsv: bool,
    h264_amf: bool,
    hevc_amf: bool,
    av1_amf: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct VendorEncFeatureFlags {
    h264: bool,
    hevc: bool,
    hevc_10bit: bool,
    av1: bool,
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

fn parse_nvencc_features(text: &str) -> VendorEncFeatureFlags {
    let mut flags = VendorEncFeatureFlags::default();
    let mut current_codec = "";

    for line in text.lines() {
        let low = line.trim().to_ascii_lowercase();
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

fn parse_qsvencc_features(text: &str) -> VendorEncFeatureFlags {
    let mut flags = VendorEncFeatureFlags::default();
    let mut current_codec = "";

    for line in text.lines() {
        let low = line.trim().to_ascii_lowercase();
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

        if current_codec == "hevc" && low.contains("10bit") {
            let after = low
                .split_once("10bit")
                .map(|(_, r)| r)
                .unwrap_or(&low);
            if after
                .split_whitespace()
                .any(|tok| tok == "o" || tok == "yes")
            {
                flags.hevc_10bit = true;
            }
        }
    }

    flags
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

fn parse_vceencc_features(text: &str) -> VendorEncFeatureFlags {
    let mut flags = VendorEncFeatureFlags::default();
    let mut current_codec: Option<&'static str> = None;
    let mut current_available = true;

    let commit_section = |flags: &mut VendorEncFeatureFlags, codec: Option<&str>, available: bool| {
        if !available {
            return;
        }
        match codec {
            Some("h264") => flags.h264 = true,
            Some("hevc") => flags.hevc = true,
            Some("av1") => flags.av1 = true,
            _ => {}
        }
    };

    for line in text.lines() {
        let low = line.trim().to_ascii_lowercase();
        if low.ends_with("encode features") {
            commit_section(&mut flags, current_codec, current_available);
            current_available = true;
            current_codec = if low.contains("h.264") || low.contains("avc") {
                Some("h264")
            } else if low.contains("h.265") || low.contains("hevc") {
                Some("hevc")
            } else if low.contains("av1") {
                Some("av1")
            } else {
                None
            };
            continue;
        }
        if low.ends_with("decode features") || low.ends_with("filter features") {
            commit_section(&mut flags, current_codec, current_available);
            current_codec = None;
            continue;
        }

        let Some(codec) = current_codec else {
            continue;
        };

        if (low.starts_with("available:") && low.contains("no"))
            || (low.starts_with("acceleration:") && low.contains("none"))
            || low.contains("not supported")
        {
            current_available = false;
        }

        if codec == "hevc" {
            if (low.contains("10bit") && low.contains("yes"))
                || (low.contains("max profile") && low.contains("main10"))
            {
                flags.hevc_10bit = true;
            }
        }
    }
    commit_section(&mut flags, current_codec, current_available);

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
        caps.av1_nvenc = enc_text.contains("av1_nvenc");
        caps.h264_qsv = enc_text.contains("h264_qsv");
        caps.hevc_qsv = enc_text.contains("hevc_qsv");
        caps.av1_qsv = enc_text.contains("av1_qsv");
        caps.h264_amf = enc_text.contains("h264_amf");
        caps.hevc_amf = enc_text.contains("hevc_amf");
        caps.av1_amf = enc_text.contains("av1_amf");
    }

    caps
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
    run_text_cmd_with_tool(bin, args, None).await
}

async fn run_text_cmd_with_tool(
    bin: &Path,
    args: &[&str],
    tool_env: Option<(ToolKind, Option<&Path>)>,
) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    if let Some((tool, ffmpeg_hint)) = tool_env {
        crate::toolchain::apply_tool_runtime_env(&mut cmd, tool, bin, ffmpeg_hint);
    }

    #[cfg(windows)]
    cmd.creation_flags(nexusmuxer_win32::CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(20), cmd.output())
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
        // AV1 encode was unavailable; AV1 decode section must be ignored
        assert!(!flags.av1);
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
            },
        ];

        sort_gpus_discrete_first(&mut gpus);
        assert_eq!(gpus[0].name, "Intel Arc A770 Graphics");
        assert_eq!(gpus[1].name, "NVIDIA GeForce RTX 2060");
        assert_eq!(gpus[2].name, "Intel(R) Iris(R) Xe Graphics");
    }
}
