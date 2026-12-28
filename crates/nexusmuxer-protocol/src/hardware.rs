use crate::job::{TargetVideoCodec, VideoEncoderBackend};
#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// GPU hardware vendor supported for accelerated encoding and decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    #[default]
    Nvidia,
    Intel,
    Amd,
}

impl GpuVendor {
    pub fn display_name(self) -> &'static str {
        match self {
            GpuVendor::Nvidia => "NVIDIA",
            GpuVendor::Intel => "Intel",
            GpuVendor::Amd => "AMD",
        }
    }
}

/// Hardware capabilities detected on the system (NVIDIA CUDA/NVENC, Intel QSV, AMD AMF/VCN, D3D11VA).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HardwareCapabilities {
    // NVIDIA
    pub cuda_available: bool,
    pub nvdec_available: bool,
    pub nvenc_available: bool,
    pub nvencc_available: bool,
    /// True only when FFmpeg's `*_nvenc` encoders successfully initialize on the installed driver.
    #[serde(default)]
    pub ffmpeg_nvenc_available: bool,
    /// Human-readable error when FFmpeg NVENC fails runtime initialization (e.g. driver/API mismatch).
    #[serde(default)]
    pub ffmpeg_nvenc_error: Option<String>,
    pub ffmpeg_cuda_hwaccel: bool,
    pub driver_version: Option<String>,
    // Intel Arc / QuickSync (QSV)
    #[serde(default)]
    pub qsv_available: bool,
    #[serde(default)]
    pub qsvencc_available: bool,
    #[serde(default)]
    pub ffmpeg_qsv_hwaccel: bool,
    #[serde(default)]
    pub intel_driver_version: Option<String>,
    // AMD Radeon / VCN (AMF)
    #[serde(default)]
    pub amf_available: bool,
    #[serde(default)]
    pub vceencc_available: bool,
    #[serde(default)]
    pub ffmpeg_amf_hwaccel: bool,
    #[serde(default)]
    pub amd_driver_version: Option<String>,
    // Generic Windows hwaccel (used for Intel/AMD hardware crop-detect & decode)
    #[serde(default)]
    pub ffmpeg_d3d11va_hwaccel: bool,
    /// Number of logical CPU threads detected on the host machine.
    #[serde(default)]
    pub cpu_logical_cores: usize,
    /// Recommended number of concurrent GPU jobs to avoid hardware encoder session / VRAM limits.
    pub recommended_max_gpu_jobs: usize,
    /// Hardware-derived maximum concurrent GPU jobs supported across detected GPUs
    /// (accounting for driver session limits, media engines, and VRAM).
    #[serde(default)]
    pub max_supported_gpu_jobs: usize,
    pub gpus: Vec<GpuDeviceInfo>,
    pub warnings: Vec<String>,
}

impl HardwareCapabilities {
    /// Returns true if any supported hardware GPU (NVIDIA, Intel, or AMD) is available.
    pub fn has_any_gpu(&self) -> bool {
        !self.gpus.is_empty()
            || self.nvenc_available
            || self.nvencc_available
            || self.ffmpeg_nvenc_available
            || self.qsv_available
            || self.amf_available
    }

    /// Selects the preferred FFmpeg `-hwaccel` backend for automatic black-bar detection.
    pub fn preferred_crop_hwaccel(&self) -> Option<&'static str> {
        self.preferred_crop_hwaccel_for(None, None)
    }

    /// Selects the preferred FFmpeg `-hwaccel` backend for decoding a specific source stream
    /// (codec + bit depth), honoring hybrid GPU decode capabilities and returning `None`
    /// when no GPU supports the requested codec (direct CPU fallback).
    pub fn preferred_crop_hwaccel_for(
        &self,
        source_codec: Option<&str>,
        source_bit_depth: Option<u8>,
    ) -> Option<&'static str> {
        if let Some(codec) = source_codec {
            if self.gpus.iter().any(GpuDeviceInfo::has_decode_info) {
                let mut seen_non_intel = false;
                for gpu in &self.gpus {
                    if gpu.supports_source_decode(codec, source_bit_depth) {
                        match gpu.vendor {
                            GpuVendor::Nvidia => {
                                if self.cuda_available && self.ffmpeg_cuda_hwaccel {
                                    return Some("cuda");
                                }
                            }
                            GpuVendor::Intel => {
                                // On hybrid NVIDIA+Intel systems, D3D11VA picks adapter #0 (NVIDIA),
                                // so always prefer QSV when targeting the Intel GPU.
                                if self.qsv_available && self.ffmpeg_qsv_hwaccel {
                                    return Some("qsv");
                                }
                                if !seen_non_intel && self.ffmpeg_d3d11va_hwaccel {
                                    return Some("d3d11va");
                                }
                            }
                            GpuVendor::Amd => {
                                if self.ffmpeg_d3d11va_hwaccel {
                                    return Some("d3d11va");
                                }
                            }
                        }
                    }
                    if gpu.vendor != GpuVendor::Intel {
                        seen_non_intel = true;
                    }
                }

                if is_tracked_hw_decode_codec(codec) {
                    return None;
                }
            }
        }

        if self.cuda_available && self.ffmpeg_cuda_hwaccel {
            Some("cuda")
        } else if (self.qsv_available || self.amf_available || !self.gpus.is_empty())
            && self.ffmpeg_d3d11va_hwaccel
        {
            Some("d3d11va")
        } else if self.qsv_available && self.ffmpeg_qsv_hwaccel {
            Some("qsv")
        } else {
            None
        }
    }

    /// Finds a GPU matching the vendor and optional vendor-native device ID.
    /// For Intel QSVEncC (1-based IDs), `Some(0)` is treated as auto/first Intel GPU.
    pub fn find_gpu(&self, vendor: GpuVendor, device_id: Option<u32>) -> Option<&GpuDeviceInfo> {
        let filtered_id =
            device_id.filter(|&id| !(vendor == GpuVendor::Intel && id == 0));
        if let Some(id) = filtered_id {
            if let Some(exact) = self
                .gpus
                .iter()
                .find(|g| g.vendor == vendor && g.device_id == id)
            {
                return Some(exact);
            }
        }
        self.gpus.iter().find(|g| g.vendor == vendor)
    }

    fn vendor_backend(&self, vendor: GpuVendor, standalone_only: bool) -> Option<VideoEncoderBackend> {
        match vendor {
            GpuVendor::Nvidia => {
                if self.nvencc_available {
                    Some(VideoEncoderBackend::NvEncC)
                } else if !standalone_only && self.ffmpeg_nvenc_available {
                    Some(VideoEncoderBackend::FfmpegNvenc)
                } else {
                    None
                }
            }
            GpuVendor::Intel => {
                if self.qsvencc_available {
                    Some(VideoEncoderBackend::QsvEncC)
                } else if !standalone_only && self.qsv_available {
                    Some(VideoEncoderBackend::FfmpegQsv)
                } else {
                    None
                }
            }
            GpuVendor::Amd => {
                if self.vceencc_available {
                    Some(VideoEncoderBackend::VceEncC)
                } else if !standalone_only && self.amf_available {
                    Some(VideoEncoderBackend::FfmpegAmf)
                } else {
                    None
                }
            }
        }
    }

    /// Selects the best hardware video encoder backend and vendor-native device ID
    /// for the requested codec, bit depth, and dynamic HDR requirement (DV/HDR10+).
    pub fn preferred_encoder_for(
        &self,
        codec: TargetVideoCodec,
        bit_depth: u8,
        require_dynamic_hdr: bool,
    ) -> Option<(VideoEncoderBackend, Option<u32>)> {
        // Pass 1: prefer standalone rigaya encoder (NVEncC/QSVEncC/VCEEncC) on a capable GPU
        // (and supporting dynamic HDR when required).
        for gpu in &self.gpus {
            if !gpu.supports_codec_encode(codec, bit_depth) {
                continue;
            }
            if require_dynamic_hdr && !gpu.supports_dynamic_hdr_encode {
                continue;
            }
            if let Some(be) = self.vendor_backend(gpu.vendor, true) {
                return Some((be, Some(gpu.device_id)));
            }
        }

        // Pass 2: allow FFmpeg encoders on any GPU supporting the requested codec/bit depth.
        for gpu in &self.gpus {
            if !gpu.supports_codec_encode(codec, bit_depth) {
                continue;
            }
            if let Some(be) = self.vendor_backend(gpu.vendor, false) {
                return Some((be, Some(gpu.device_id)));
            }
        }

        // Pass 3: fallback when no GPU entry matched (e.g. incomplete probing / empty list).
        let fallback = if self.nvencc_available {
            Some(VideoEncoderBackend::NvEncC)
        } else if self.qsvencc_available {
            Some(VideoEncoderBackend::QsvEncC)
        } else if self.vceencc_available {
            Some(VideoEncoderBackend::VceEncC)
        } else if self.ffmpeg_nvenc_available {
            Some(VideoEncoderBackend::FfmpegNvenc)
        } else if self.qsv_available {
            Some(VideoEncoderBackend::FfmpegQsv)
        } else if self.amf_available {
            Some(VideoEncoderBackend::FfmpegAmf)
        } else {
            None
        };
        fallback.map(|be| (be, None))
    }

    /// Selects the best hardware video encoder backend based on detected GPUs (discrete-first)
    /// and available standalone tools (NVEncC / QSVEncC / VCEEncC preferred over FFmpeg).
    pub fn preferred_encoder_backend(&self) -> Option<VideoEncoderBackend> {
        self.preferred_encoder_for(TargetVideoCodec::Hevc, 10, false)
            .map(|(b, _)| b)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct GpuDeviceInfo {
    /// Vendor-native `-d` device index (0-based for NVIDIA & AMD, 1-based for Intel QSVEncC).
    pub device_id: u32,
    #[serde(default)]
    pub vendor: GpuVendor,
    pub name: String,
    pub vram_mb: Option<u32>,
    #[serde(default)]
    pub driver_version: Option<String>,
    #[serde(alias = "supports_h264_nvenc")]
    pub supports_h264: bool,
    #[serde(alias = "supports_hevc_nvenc")]
    pub supports_hevc: bool,
    #[serde(alias = "supports_hevc_10bit_nvenc")]
    pub supports_hevc_10bit: bool,
    #[serde(alias = "supports_av1_nvenc")]
    pub supports_av1: bool,
    /// True when the native encoder (NVEncC / QSVEncC / VCEEncC) can inject/preserve
    /// Dolby Vision RPU and HDR10+ metadata during GPU encoding.
    #[serde(alias = "supports_nvencc_dv_hdr10plus")]
    pub supports_dynamic_hdr_encode: bool,
    /// Hardware decode capabilities used for workload-aware GPU routing.
    #[serde(default)]
    pub supports_h264_decode: bool,
    #[serde(default)]
    pub supports_hevc_decode: bool,
    #[serde(default)]
    pub supports_hevc_10bit_decode: bool,
    #[serde(default)]
    pub supports_av1_decode: bool,
    #[serde(default)]
    pub supports_vp9_decode: bool,
    /// True when this device is an integrated GPU (iGPU) sharing system RAM.
    #[serde(default)]
    pub is_integrated: bool,
}

impl GpuDeviceInfo {
    /// Returns true if hardware decode capability info was populated for this GPU.
    pub fn has_decode_info(&self) -> bool {
        self.supports_h264_decode
            || self.supports_hevc_decode
            || self.supports_hevc_10bit_decode
            || self.supports_av1_decode
            || self.supports_vp9_decode
    }

    /// Returns true if this GPU supports hardware encoding for the given target codec and bit depth.
    pub fn supports_codec_encode(&self, codec: TargetVideoCodec, bit_depth: u8) -> bool {
        match codec {
            TargetVideoCodec::H264 => self.supports_h264 && bit_depth <= 8,
            TargetVideoCodec::Hevc => self.supports_hevc && (bit_depth <= 8 || self.supports_hevc_10bit),
            TargetVideoCodec::Av1 => self.supports_av1,
        }
    }

    /// Returns true if this GPU supports hardware decoding for the specified source codec and bit depth.
    pub fn supports_source_decode(&self, source_codec: &str, source_bit_depth: Option<u8>) -> bool {
        let low = source_codec.to_ascii_lowercase();
        if low.contains("av1") || low.contains("av01") {
            self.supports_av1_decode
        } else if low.contains("hevc")
            || low.contains("h265")
            || low.contains("h.265")
            || low.contains("hev1")
            || low.contains("hvc1")
        {
            if source_bit_depth.unwrap_or(8) >= 10 {
                self.supports_hevc_10bit_decode
            } else {
                self.supports_hevc_decode || self.supports_hevc_10bit_decode
            }
        } else if low.contains("h264") || low.contains("avc") || low.contains("h.264") {
            self.supports_h264_decode
        } else if low.contains("vp9") {
            self.supports_vp9_decode
        } else {
            false
        }
    }
}

fn is_tracked_hw_decode_codec(source_codec: &str) -> bool {
    let low = source_codec.to_ascii_lowercase();
    low.contains("av1")
        || low.contains("av01")
        || low.contains("hevc")
        || low.contains("h265")
        || low.contains("h.265")
        || low.contains("hev1")
        || low.contains("hvc1")
        || low.contains("h264")
        || low.contains("avc")
        || low.contains("h.264")
        || low.contains("vp9")
}

/// Crop box in pixels from the 4 edges (compatible with Dolby Vision RPU L5
/// and NVEncC / QSVEncC / VCEEncC hardware crop filters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CropBox {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

impl CropBox {
    pub fn is_zero(self) -> bool {
        self.top == 0 && self.bottom == 0 && self.left == 0 && self.right == 0
    }
}

/// Result of automatic black-bar detection (via GPU hwaccel or CPU fallback).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AutoCropResult {
    pub source_width: u32,
    pub source_height: u32,
    pub active_width: u32,
    pub active_height: u32,
    pub crop: CropBox,
    pub used_cuda: bool,
    /// Hardware acceleration method actually used (e.g. "cuda", "d3d11va", "qsv"), or None for CPU.
    #[serde(default)]
    pub hwaccel_used: Option<String>,
    pub samples_analyzed: usize,
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtx_2060() -> GpuDeviceInfo {
        GpuDeviceInfo {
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
        }
    }

    fn iris_xe() -> GpuDeviceInfo {
        GpuDeviceInfo {
            device_id: 1,
            vendor: GpuVendor::Intel,
            name: "Intel Iris Xe Graphics".into(),
            vram_mb: Some(1024),
            driver_version: Some("31.0.101.3222".into()),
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
        }
    }

    fn arc_a770() -> GpuDeviceInfo {
        GpuDeviceInfo {
            device_id: 1,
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
        }
    }

    #[test]
    fn hybrid_rtx_2060_and_iris_xe_routes_av1_decode_to_qsv_and_dv_hevc_to_nvidia() {
        let caps = HardwareCapabilities {
            cuda_available: true,
            nvdec_available: true,
            nvenc_available: true,
            nvencc_available: true,
            ffmpeg_cuda_hwaccel: true,
            qsv_available: true,
            qsvencc_available: true,
            ffmpeg_qsv_hwaccel: true,
            ffmpeg_d3d11va_hwaccel: true,
            gpus: vec![rtx_2060(), iris_xe()],
            ..Default::default()
        };

        assert_eq!(caps.preferred_crop_hwaccel_for(Some("av1"), Some(10)), Some("qsv"));
        assert_eq!(caps.preferred_crop_hwaccel_for(Some("hevc"), Some(10)), Some("cuda"));
        assert_eq!(
            caps.preferred_encoder_for(TargetVideoCodec::Hevc, 10, true),
            Some((VideoEncoderBackend::NvEncC, Some(0)))
        );
        // Neither GPU encodes AV1 on RTX 2060 + Iris Xe Tiger Lake.
        assert!(!caps.gpus[0].supports_av1);
        assert!(!caps.gpus[1].supports_av1);
    }

    #[test]
    fn hybrid_rtx_2060_and_intel_arc_routes_av1_encode_to_qsvencc() {
        let caps = HardwareCapabilities {
            cuda_available: true,
            nvdec_available: true,
            nvenc_available: true,
            nvencc_available: true,
            ffmpeg_cuda_hwaccel: true,
            qsv_available: true,
            qsvencc_available: true,
            ffmpeg_qsv_hwaccel: true,
            ffmpeg_d3d11va_hwaccel: true,
            gpus: vec![rtx_2060(), arc_a770()],
            ..Default::default()
        };

        assert_eq!(
            caps.preferred_encoder_for(TargetVideoCodec::Av1, 10, true),
            Some((VideoEncoderBackend::QsvEncC, Some(1)))
        );
        assert_eq!(
            caps.preferred_encoder_for(TargetVideoCodec::Hevc, 10, true),
            Some((VideoEncoderBackend::NvEncC, Some(0)))
        );
    }

    #[test]
    fn single_rtx_2060_returns_cpu_fallback_for_av1_decode() {
        let caps = HardwareCapabilities {
            cuda_available: true,
            nvdec_available: true,
            nvenc_available: true,
            nvencc_available: true,
            ffmpeg_cuda_hwaccel: true,
            ffmpeg_d3d11va_hwaccel: true,
            gpus: vec![rtx_2060()],
            ..Default::default()
        };

        assert_eq!(caps.preferred_crop_hwaccel_for(Some("av1"), Some(8)), None);
        assert_eq!(caps.preferred_crop_hwaccel_for(Some("hevc"), Some(10)), Some("cuda"));
    }

    #[test]
    fn preferred_encoder_requires_ffmpeg_nvenc_available_not_only_nvenc_available() {
        let incompatible = HardwareCapabilities {
            nvenc_available: true,
            nvencc_available: false,
            ffmpeg_nvenc_available: false,
            gpus: vec![rtx_2060()],
            ..Default::default()
        };
        assert_eq!(
            incompatible.preferred_encoder_for(TargetVideoCodec::Hevc, 10, false),
            None
        );

        let compatible = HardwareCapabilities {
            ffmpeg_nvenc_available: true,
            ..incompatible
        };
        assert_eq!(
            compatible.preferred_encoder_for(TargetVideoCodec::Hevc, 10, false),
            Some((VideoEncoderBackend::FfmpegNvenc, Some(0)))
        );
    }
}