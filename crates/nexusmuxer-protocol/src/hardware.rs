use crate::job::VideoEncoderBackend;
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
    /// Recommended number of concurrent GPU jobs to avoid hardware encoder session / VRAM limits.
    pub recommended_max_gpu_jobs: usize,
    pub gpus: Vec<GpuDeviceInfo>,
    pub warnings: Vec<String>,
}

impl HardwareCapabilities {
    /// Returns true if any supported hardware GPU (NVIDIA, Intel, or AMD) is available.
    pub fn has_any_gpu(&self) -> bool {
        !self.gpus.is_empty() || self.nvenc_available || self.qsv_available || self.amf_available
    }

    /// Selects the preferred FFmpeg `-hwaccel` backend for automatic black-bar detection.
    pub fn preferred_crop_hwaccel(&self) -> Option<&'static str> {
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

    /// Selects the best hardware video encoder backend based on detected GPUs (discrete-first)
    /// and available standalone tools (NVEncC / QSVEncC / VCEEncC preferred over FFmpeg).
    pub fn preferred_encoder_backend(&self) -> Option<VideoEncoderBackend> {
        for gpu in &self.gpus {
            match gpu.vendor {
                GpuVendor::Nvidia => {
                    if self.nvencc_available {
                        return Some(VideoEncoderBackend::NvEncC);
                    }
                    if self.nvenc_available {
                        return Some(VideoEncoderBackend::FfmpegNvenc);
                    }
                }
                GpuVendor::Intel => {
                    if self.qsvencc_available {
                        return Some(VideoEncoderBackend::QsvEncC);
                    }
                    if self.qsv_available {
                        return Some(VideoEncoderBackend::FfmpegQsv);
                    }
                }
                GpuVendor::Amd => {
                    if self.vceencc_available {
                        return Some(VideoEncoderBackend::VceEncC);
                    }
                    if self.amf_available {
                        return Some(VideoEncoderBackend::FfmpegAmf);
                    }
                }
            }
        }

        if self.nvencc_available {
            Some(VideoEncoderBackend::NvEncC)
        } else if self.qsvencc_available {
            Some(VideoEncoderBackend::QsvEncC)
        } else if self.vceencc_available {
            Some(VideoEncoderBackend::VceEncC)
        } else if self.nvenc_available {
            Some(VideoEncoderBackend::FfmpegNvenc)
        } else if self.qsv_available {
            Some(VideoEncoderBackend::FfmpegQsv)
        } else if self.amf_available {
            Some(VideoEncoderBackend::FfmpegAmf)
        } else {
            None
        }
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