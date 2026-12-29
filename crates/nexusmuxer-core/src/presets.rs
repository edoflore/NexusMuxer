use crate::scratch::ScratchManager;
use nexusmuxer_protocol::{
    AudioTranscodeSpec, CleanupPolicy, ContainerFormat, CustomAudioRule, CustomDvRule,
    CustomHdr10PlusRule, CustomPresetSpec, CustomSubtitleRule, CustomVideoRule, DemuxSidecarKind,
    DemuxSidecarSpec, DolbyVisionProfile, DvConvertTargetProfile, DvProcessingMode,
    FelBakeEncoderBackend, HardwareCapabilities, Hdr10PlusProcessingMode, HdrProcessingOp,
    JobOutputMode, JobSpec, MediaGraph, Mp4DvMuxerMode, PresetApplyResult, PresetCategory,
    PresetInfo, SubtitleOcrSpec, TargetAudioCodec, TargetSubtitleFormat, Track, TrackAction,
    TrackDetails, TrackKind, TrackOperation, VideoCropMode, VideoEncoderBackend,
    VideoHdrEncodeMode, VideoQualityRange, VideoRateControl, VideoTranscodeSpec,
};
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PresetError {
    #[error("Unknown preset: '{0}'")]
    UnknownPreset(String),

    #[error("No source files provided to the Rule Engine")]
    NoInputs,

    #[error("Invalid preset ID '{0}': use only lowercase letters, digits, '_' or '-' (max 64 characters)")]
    InvalidPresetId(String),

    #[error("Cannot overwrite or delete a built-in preset: '{0}'")]
    BuiltInImmutable(String),

    #[error("Invalid video quality {value}: allowed range is {min:.0}..={max:.0}")]
    InvalidQuality { value: f32, min: f32, max: f32 },

    #[error("User preset store I/O error: {0}")]
    StoreIo(#[from] std::io::Error),

    #[error("User preset JSON serialization error: {0}")]
    StoreJson(#[from] serde_json::Error),
}

/// Options for customizing how a Smart Preset is applied.
#[derive(Debug, Clone)]
pub struct PresetApplyOptions {
    pub output_path: PathBuf,
    /// Preferred languages in priority order (e.g. `["eng", "ita"]`).
    pub preferred_languages: Vec<String>,
    pub scratch_dir: Option<PathBuf>,
    /// Optional cleanup policy override (`None` defaults to `CleanupPolicy::AlwaysDelete`).
    pub cleanup_policy: Option<CleanupPolicy>,
    /// Optional preferred GPU encoder backend used when applying vendor-agnostic `TranscodeGpu` rules.
    pub preferred_gpu_backend: Option<VideoEncoderBackend>,
    /// Optional detected GPU capabilities used for workload-aware GPU selection (codec/bit depth/HDR).
    pub hardware: Option<HardwareCapabilities>,
}

impl Default for PresetApplyOptions {
    fn default() -> Self {
        Self {
            output_path: PathBuf::from("output.mkv"),
            preferred_languages: vec!["eng".into()],
            scratch_dir: None,
            cleanup_policy: None,
            preferred_gpu_backend: None,
            hardware: None,
        }
    }
}

pub struct RuleEngine;


/// Manages persistence of user custom presets in `%AppData%\NexusMuxer\presets\`.
#[derive(Debug, Clone)]
pub struct CustomPresetStore {
    root_dir: Option<PathBuf>,
}

impl Default for CustomPresetStore {
    fn default() -> Self {
        Self {
            root_dir: nexusmuxer_win32::default_presets_dir(),
        }
    }
}

const KNOWN_CONTAINER_EXTS: &[&str] = &[
    "mkv", "mp4", "m4v", "mov", "ts", "m2ts", "mts", "webm", "avi", "mpg", "mpeg", "iso",
    "flv", "wmv", "ogv", "mka", "m4a",
];

fn container_output_extension(container: ContainerFormat) -> &'static str {
    match container {
        ContainerFormat::Matroska => "mkv",
        ContainerFormat::WebM => "webm",
        ContainerFormat::Mp4 => "mp4",
        ContainerFormat::Mov => "mov",
        ContainerFormat::MpegTs => "ts",
        ContainerFormat::M2ts => "m2ts",
        _ => "mkv",
    }
}

pub fn ensure_output_extension(path: &std::path::Path, container: ContainerFormat) -> PathBuf {
    let target_ext = container_output_extension(container);
    let current_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if current_ext.as_deref() == Some(target_ext) {
        return path.to_path_buf();
    }
    if let Some(ext) = current_ext.as_deref() {
        if KNOWN_CONTAINER_EXTS.contains(&ext) {
            return path.with_extension(target_ext);
        }
    }
    let mut os = path.as_os_str().to_os_string();
    os.push(".");
    os.push(target_ext);
    PathBuf::from(os)
}

impl CustomPresetStore {
    pub fn with_dir(dir: PathBuf) -> Self {
        Self {
            root_dir: Some(dir),
        }
    }

    pub fn root_dir(&self) -> Option<&std::path::Path> {
        self.root_dir.as_deref()
    }

    pub fn list_specs(&self) -> Vec<CustomPresetSpec> {
        let Some(dir) = &self.root_dir else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };

        let mut list = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(".part."))
            {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(spec) = serde_json::from_str::<CustomPresetSpec>(&raw) {
                    list.push(spec);
                }
            }
        }
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    pub fn get(&self, preset_id: &str) -> Option<CustomPresetSpec> {
        validate_custom_id_format(preset_id).ok()?;
        let path = self.preset_path(preset_id)?;
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str::<CustomPresetSpec>(&raw).ok()
    }

    pub fn save(&self, preset: &CustomPresetSpec) -> Result<PresetInfo, PresetError> {
        validate_custom_id_format(&preset.id)?;
        if RuleEngine::is_builtin_id(&preset.id) {
            return Err(PresetError::BuiltInImmutable(preset.id.clone()));
        }
        validate_custom_video_rule(&preset.video_rule)?;
        let dir = self.root_dir.as_ref().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "User preset directory is not available",
            )
        })?;
        std::fs::create_dir_all(dir)?;

        let final_path = dir.join(format!("{}.json", preset.id));
        let part_path = dir.join(format!("{}.part.json", preset.id));
        let json = serde_json::to_string_pretty(preset)?;
        std::fs::write(&part_path, json)?;
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        std::fs::rename(&part_path, &final_path)?;

        Ok(custom_spec_to_info(preset))
    }

    pub fn delete(&self, preset_id: &str) -> Result<bool, PresetError> {
        validate_custom_id_format(preset_id)?;
        if RuleEngine::is_builtin_id(preset_id) {
            return Err(PresetError::BuiltInImmutable(preset_id.to_string()));
        }
        let Some(path) = self.preset_path(preset_id) else {
            return Ok(false);
        };
        if !path.is_file() {
            return Ok(false);
        }
        std::fs::remove_file(path)?;
        Ok(true)
    }

    fn preset_path(&self, preset_id: &str) -> Option<PathBuf> {
        self.root_dir
            .as_ref()
            .map(|d| d.join(format!("{preset_id}.json")))
    }
}

pub fn custom_spec_to_info(spec: &CustomPresetSpec) -> PresetInfo {
    let requires_gpu = matches!(
        &spec.video_rule,
        CustomVideoRule::TranscodeNvEncC { .. } | CustomVideoRule::BakeDv7FelTo81 { .. }
    ) || matches!(
        &spec.video_rule,
        CustomVideoRule::TranscodeGpu { backend, .. }
            if *backend != Some(VideoEncoderBackend::FfmpegCpu)
    ) || matches!(
        &spec.video_rule,
        CustomVideoRule::AdvancedHdr {
            dolby_vision: CustomDvRule::BakeDv7FelTo81 { backend, .. },
            ..
        } if *backend != Some(FelBakeEncoderBackend::X265)
    );
    let target_hint = if !spec.target_hint.trim().is_empty() {
        spec.target_hint.clone()
    } else if spec.is_demux {
        "Destination folder (custom demux)".into()
    } else {
        format!(
            "Custom {:?} container",
            spec.target_container.unwrap_or(ContainerFormat::Matroska)
        )
    };
    PresetInfo {
        id: spec.id.clone(),
        name: spec.name.clone(),
        category: PresetCategory::Custom,
        description: spec.description.clone(),
        target_hint,
        requires_gpu,
        is_demux: spec.is_demux,
        is_custom: true,
    }
}

fn validate_custom_id_format(id: &str) -> Result<(), PresetError> {
    if id.is_empty() || id.len() > 64 {
        return Err(PresetError::InvalidPresetId(id.to_string()));
    }
    let valid = id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid {
        return Err(PresetError::InvalidPresetId(id.to_string()));
    }
    Ok(())
}

fn validate_custom_video_rule(rule: &CustomVideoRule) -> Result<(), PresetError> {
    let check = |value: f32, range: VideoQualityRange| -> Result<(), PresetError> {
        if !range.contains(value) {
            return Err(PresetError::InvalidQuality {
                value,
                min: range.min,
                max: range.max,
            });
        }
        Ok(())
    };

    match rule {
        CustomVideoRule::TranscodeGpu {
            backend,
            codec,
            quality,
            ..
        } => {
            let range = backend
                .map(|b| b.quality_range(*codec))
                .unwrap_or_else(|| VideoQualityRange::auto_for_codec(*codec));
            check(*quality, range)?;
        }
        CustomVideoRule::TranscodeNvEncC { codec, qvbr, .. } => {
            check(*qvbr, VideoEncoderBackend::NvEncC.quality_range(*codec))?;
        }
        CustomVideoRule::BakeDv7FelTo81 {
            backend, quality, ..
        }
        | CustomVideoRule::AdvancedHdr {
            dolby_vision:
                CustomDvRule::BakeDv7FelTo81 {
                    backend, quality, ..
                },
            ..
        } => {
            let range = backend
                .map(|b| b.quality_range())
                .unwrap_or_else(VideoQualityRange::auto_for_fel_bake);
            check(*quality, range)?;
        }
        _ => {}
    }

    Ok(())
}

impl RuleEngine {
    /// Returns the list of built-in NexusMuxer presets.
    pub fn list_presets() -> Vec<PresetInfo> {
        vec![
            PresetInfo {
                id: "universal_mp4_dv".into(),
                name: "Universal MP4 (MP4Box DV 8.1 + E-AC3)".into(),
                category: PresetCategory::Universal,
                description: "Packages into .mp4 with MP4Box preserving FPS and Dolby Vision 8.1, converts incompatible audio (DTS/TrueHD/FLAC) to E-AC3, and applies SRT OCR to graphical subtitles.".into(),
                target_hint: "High cross-device compatibility .mp4 file".into(),
                requires_gpu: false,
                is_demux: false,
                is_custom: false,
            },
            PresetInfo {
                id: "audio_extract_eac3".into(),
                name: "Audio Only -> E-AC3 1536 kbps (Demux + Convert)".into(),
                category: PresetCategory::AudioOnly,
                description: "Extracts and converts audio tracks in preferred languages to Dolby Digital Plus (E-AC3) without touching the video (fast alternative to XMedia Recode).".into(),
                target_hint: "Destination folder containing extracted .eac3 files".into(),
                requires_gpu: false,
                is_demux: true,
                is_custom: false,
            },
            PresetInfo {
                id: "audio_extract_wav24".into(),
                name: "Audio Only -> WAV PCM 24-bit Lossless".into(),
                category: PresetCategory::AudioOnly,
                description: "Decodes selected audio tracks to uncompressed 24-bit PCM WAV (auto RF64 for >4 GiB) with bit-for-bit lossless master quality.".into(),
                target_hint: "Destination folder containing 24-bit PCM .wav files".into(),
                requires_gpu: false,
                is_demux: true,
                is_custom: false,
            },
            PresetInfo {
                id: "pure_demux_all".into(),
                name: "Full Pure Demux (Streams + RPU + HDR10+ + Chapters)".into(),
                category: PresetCategory::Demux,
                description: "Extracts all elementary components into a folder (.hevc, raw audio tracks, subtitles, XML chapters, attachments, and RPU/HDR10+ sidecars if present).".into(),
                target_hint: "Destination folder with all separated elementary components".into(),
                requires_gpu: false,
                is_demux: true,
                is_custom: false,
            },
        ]
    }

    pub fn is_builtin_id(preset_id: &str) -> bool {
        Self::list_presets().iter().any(|p| p.id == preset_id)
    }

    /// Lists all available presets: built-ins followed by user custom presets.
    pub fn list_all_presets(store: &CustomPresetStore) -> Vec<PresetInfo> {
        let mut all = Self::list_presets();
        for custom in store.list_specs() {
            if !all.iter().any(|p| p.id == custom.id) {
                all.push(custom_spec_to_info(&custom));
            }
        }
        all
    }

    /// Finds a preset (built-in or custom) by ID.
    pub fn find_preset_info(preset_id: &str, store: &CustomPresetStore) -> Option<PresetInfo> {
        Self::list_all_presets(store)
            .into_iter()
            .find(|p| p.id == preset_id)
    }

    /// Applies a built-in preset or looks up a custom preset in the user store.
    pub fn apply_preset_with_store(
        preset_id: &str,
        graphs: &[MediaGraph],
        options: &PresetApplyOptions,
        store: &CustomPresetStore,
    ) -> Result<PresetApplyResult, PresetError> {
        match Self::apply_preset(preset_id, graphs, options) {
            Ok(res) => Ok(res),
            Err(PresetError::UnknownPreset(_)) => {
                if let Some(custom) = store.get(preset_id) {
                    Self::apply_custom_preset(&custom, graphs, options)
                } else {
                    Err(PresetError::UnknownPreset(preset_id.to_string()))
                }
            }
            Err(other) => Err(other),
        }
    }

    /// Applies a user `CustomPresetSpec` to the inspected `MediaGraph` inputs.
    pub fn apply_custom_preset(
        custom: &CustomPresetSpec,
        graphs: &[MediaGraph],
        options: &PresetApplyOptions,
    ) -> Result<PresetApplyResult, PresetError> {
        if graphs.is_empty() {
            return Err(PresetError::NoInputs);
        }

        let raw_langs = if !options.preferred_languages.is_empty() {
            &options.preferred_languages
        } else if !custom.preferred_languages.is_empty() {
            &custom.preferred_languages
        } else {
            &Vec::new()
        };
        let langs: Vec<String> = if raw_langs.is_empty() {
            vec!["eng".into()]
        } else {
            raw_langs.iter().map(|l| normalize_lang(l)).collect()
        };

        let mut track_ops = Vec::new();
        let mut decisions = Vec::new();
        let warnings = Vec::new();
        let primary_lang = langs.first().map(String::as_str).unwrap_or("eng");
        let mut assigned_default_audio = false;

        for (in_idx, graph) in graphs.iter().enumerate() {
            let has_matching_audio = graph
                .tracks
                .iter()
                .any(|t| t.kind == TrackKind::Audio && track_matches_langs(t, &langs));

            for t in &graph.tracks {
                match t.kind {
                    TrackKind::Video => {
                        let action = match &custom.video_rule {
                            CustomVideoRule::Copy => {
                                decisions.push(format!(
                                    "Input #{in_idx} Video #{}: bit-exact copy (custom preset '{}').",
                                    t.index, custom.id
                                ));
                                TrackAction::Copy
                            }
                            CustomVideoRule::AdvancedHdr {
                                dolby_vision,
                                hdr10_plus,
                            } => resolve_custom_advanced_hdr_action(
                                in_idx,
                                t,
                                dolby_vision,
                                hdr10_plus,
                                options,
                                &mut decisions,
                            ),
                            CustomVideoRule::Drop => TrackAction::Drop,
                            CustomVideoRule::ConvertDv7To81 { crop_rpu } => {
                                let is_dv7 = matches!(
                                    &t.details,
                                    TrackDetails::Video(v)
                                        if v.hdr
                                            .dolby_vision
                                            .as_ref()
                                            .is_some_and(|dv| dv.profile == DolbyVisionProfile::Profile7)
                                );
                                if is_dv7 {
                                    decisions.push(format!(
                                        "Input #{in_idx} Video #{}: DV Profile 7 -> 8.1 (crop_rpu={crop_rpu}).",
                                        t.index
                                    ));
                                    TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 {
                                        crop_rpu: *crop_rpu,
                                        explicit_crop: None,
                                    })
                                } else {
                                    TrackAction::Copy
                                }
                            }
                            CustomVideoRule::BakeDv7FelTo81 {
                                backend,
                                quality,
                                preset,
                                auto_crop,
                                use_vs_resizer,
                            } => {
                                let dv_info = match &t.details {
                                    TrackDetails::Video(v) => v.hdr.dolby_vision.as_ref(),
                                    _ => None,
                                };
                                if let Some(dv) = dv_info.filter(|d| d.profile == DolbyVisionProfile::Profile7) {
                                    let is_mel = dv.enhancement_layer
                                        == Some(nexusmuxer_protocol::EnhancementLayerType::Mel);
                                    if is_mel {
                                        decisions.push(format!(
                                            "Input #{in_idx} Video #{}: DV Profile 7 MEL detected -> lossless conversion to Profile 8.1.",
                                            t.index
                                        ));
                                        TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 {
                                            crop_rpu: *auto_crop,
                                            explicit_crop: None,
                                        })
                                    } else {
                                        let resolved_backend = backend.unwrap_or_else(|| {
                                            if let Some(hw) = options.hardware.as_ref() {
                                                if hw.nvencc_available {
                                                    nexusmuxer_protocol::FelBakeEncoderBackend::NvEncC
                                                } else if hw.qsvencc_available {
                                                    nexusmuxer_protocol::FelBakeEncoderBackend::QsvEncC
                                                } else if hw.vceencc_available {
                                                    nexusmuxer_protocol::FelBakeEncoderBackend::VceEncC
                                                } else {
                                                    nexusmuxer_protocol::FelBakeEncoderBackend::X265
                                                }
                                            } else {
                                                nexusmuxer_protocol::FelBakeEncoderBackend::NvEncC
                                            }
                                        });
                                        let resolved_device_id = resolved_backend.vendor().and_then(|v| {
                                            options
                                                .hardware
                                                .as_ref()
                                                .and_then(|hw| hw.find_gpu(v, None))
                                                .map(|g| g.device_id)
                                        });
                                        let clamped_q = resolved_backend.quality_range().clamp(*quality);
                                        decisions.push(format!(
                                            "Input #{in_idx} Video #{}: DV Profile 7 FEL -> bake into Profile 8.1 via {resolved_backend:?} (Q={clamped_q}).",
                                            t.index
                                        ));
                                        TrackAction::ProcessHdr(HdrProcessingOp::BakeDv7FelTo81 {
                                            backend: resolved_backend,
                                            gpu_device_id: resolved_device_id,
                                            quality: clamped_q,
                                            preset: preset
                                                .clone()
                                                .or_else(|| Some(resolved_backend.default_preset().into())),
                                            crop: if *auto_crop {
                                                VideoCropMode::AutoHw
                                            } else {
                                                VideoCropMode::None
                                            },
                                            use_vs_resizer: *use_vs_resizer,
                                        })
                                    }
                                } else {
                                    TrackAction::Copy
                                }
                            }
                            CustomVideoRule::StripDvToHdr10 => {
                                let has_dv = matches!(
                                    &t.details,
                                    TrackDetails::Video(v) if v.hdr.dolby_vision.is_some()
                                );
                                if has_dv {
                                    decisions.push(format!(
                                        "Input #{in_idx} Video #{}: strip Dolby Vision -> HDR10.",
                                        t.index
                                    ));
                                    TrackAction::ProcessHdr(HdrProcessingOp::StripDolbyVisionToHdr10)
                                } else {
                                    TrackAction::Copy
                                }
                            }
                            CustomVideoRule::StripHdr10Plus => {
                                let has_h10p = matches!(
                                    &t.details,
                                    TrackDetails::Video(v) if v.hdr.has_hdr10_plus
                                );
                                if has_h10p {
                                    TrackAction::ProcessHdr(HdrProcessingOp::StripHdr10Plus)
                                } else {
                                    TrackAction::Copy
                                }
                            }
                            CustomVideoRule::ConvertHdr10PlusToDv81 => {
                                let has_h10p = matches!(
                                    &t.details,
                                    TrackDetails::Video(v) if v.hdr.has_hdr10_plus
                                );
                                if has_h10p {
                                    TrackAction::ProcessHdr(HdrProcessingOp::ConvertHdr10PlusToDv81)
                                } else {
                                    TrackAction::Copy
                                }
                            }
                            CustomVideoRule::TranscodeNvEncC {
                                codec,
                                bit_depth,
                                qvbr,
                                preset,
                                preserve_dynamic_hdr,
                                auto_crop,
                            } => {
                                let hdr_mode = if *preserve_dynamic_hdr {
                                    match &t.details {
                                        TrackDetails::Video(v)
                                            if v.hdr.dolby_vision.is_some() || v.hdr.has_hdr10_plus =>
                                        {
                                            VideoHdrEncodeMode::PreserveDynamicHdr
                                        }
                                        TrackDetails::Video(v) if v.hdr.is_hdr10 || v.hdr.is_hlg => {
                                            VideoHdrEncodeMode::Hdr10Only
                                        }
                                        _ => VideoHdrEncodeMode::Sdr,
                                    }
                                } else {
                                    VideoHdrEncodeMode::Hdr10Only
                                };
                                let clamped_qvbr = VideoEncoderBackend::NvEncC
                                    .quality_range(*codec)
                                    .clamp(*qvbr);
                                decisions.push(format!(
                                    "Input #{in_idx} Video #{}: NVEncC GPU encoding ({codec:?} {bit_depth}-bit QVBR {clamped_qvbr}).",
                                    t.index
                                ));
                                TrackAction::TranscodeVideo(VideoTranscodeSpec {
                                    backend: VideoEncoderBackend::NvEncC,
                                    codec: *codec,
                                    gpu_device_id: Some(0),
                                    rate_control: VideoRateControl::ConstantQuality {
                                        value: clamped_qvbr,
                                    },
                                    preset: preset.clone().or_else(|| Some("P6".into())),
                                    bit_depth: *bit_depth,
                                    hdr_mode,
                                    crop: if *auto_crop {
                                        VideoCropMode::AutoCuda
                                    } else {
                                        VideoCropMode::None
                                    },
                                    resize: None,
                                    target_fps: None,
                                    fps_mode: nexusmuxer_protocol::VideoFpsChangeMode::KeepDuration,
                                    preserve_audio_pitch: true,
                                })
                            }
                            CustomVideoRule::TranscodeGpu {
                                backend,
                                codec,
                                bit_depth,
                                quality,
                                preset,
                                preserve_dynamic_hdr,
                                auto_crop,
                            } => {
                                let hdr_mode = if *preserve_dynamic_hdr {
                                    match &t.details {
                                        TrackDetails::Video(v)
                                            if v.hdr.dolby_vision.is_some()
                                                || v.hdr.has_hdr10_plus =>
                                        {
                                            VideoHdrEncodeMode::PreserveDynamicHdr
                                        }
                                        TrackDetails::Video(v)
                                            if v.hdr.is_hdr10 || v.hdr.is_hlg =>
                                        {
                                            VideoHdrEncodeMode::Hdr10Only
                                        }
                                        _ => VideoHdrEncodeMode::Sdr,
                                    }
                                } else {
                                    VideoHdrEncodeMode::Hdr10Only
                                };
                                let require_dynamic_hdr =
                                    hdr_mode == VideoHdrEncodeMode::PreserveDynamicHdr;
                                let (resolved_backend, resolved_device_id) = match backend {
                                    Some(explicit) => (
                                        *explicit,
                                        explicit.vendor().and_then(|v| {
                                            options
                                                .hardware
                                                .as_ref()
                                                .and_then(|hw| hw.find_gpu(v, None))
                                                .map(|g| g.device_id)
                                        }),
                                    ),
                                    None => {
                                        if let Some((be, dev_id)) = options
                                            .hardware
                                            .as_ref()
                                            .and_then(|hw| {
                                                hw.preferred_encoder_for(
                                                    *codec,
                                                    *bit_depth,
                                                    require_dynamic_hdr,
                                                )
                                            })
                                        {
                                            (be, dev_id)
                                        } else {
                                            let default_fallback = if options.hardware.is_some() {
                                                VideoEncoderBackend::FfmpegCpu
                                            } else {
                                                VideoEncoderBackend::NvEncC
                                            };
                                            (
                                                options
                                                    .preferred_gpu_backend
                                                    .unwrap_or(default_fallback),
                                                None,
                                            )
                                        }
                                    }
                                };
                                let mode_label = if resolved_backend.is_gpu() {
                                    "GPU encoding"
                                } else {
                                    "CPU software encoding"
                                };
                                let clamped_q = resolved_backend
                                    .quality_range(*codec)
                                    .clamp(*quality);
                                decisions.push(format!(
                                    "Input #{in_idx} Video #{}: {mode_label} via {resolved_backend:?} ({codec:?} {bit_depth}-bit Q={clamped_q}).",
                                    t.index
                                ));
                                TrackAction::TranscodeVideo(VideoTranscodeSpec {
                                    backend: resolved_backend,
                                    codec: *codec,
                                    gpu_device_id: resolved_device_id,
                                    rate_control: VideoRateControl::ConstantQuality {
                                        value: clamped_q,
                                    },
                                    preset: preset
                                        .clone()
                                        .or_else(|| Some(resolved_backend.default_preset().into())),
                                    bit_depth: *bit_depth,
                                    hdr_mode,
                                    crop: if *auto_crop {
                                        VideoCropMode::AutoHw
                                    } else {
                                        VideoCropMode::None
                                    },
                                    resize: None,
                                    target_fps: None,
                                    fps_mode: nexusmuxer_protocol::VideoFpsChangeMode::KeepDuration,
                                    preserve_audio_pitch: true,
                                })
                            }
                        };
                        let set_def = (!matches!(action, TrackAction::Drop)).then_some(true);
                        track_ops.push(base_op(in_idx, t.index, action, set_def, None));
                    }
                    TrackKind::Audio => {
                        let drop_for_commentary = custom.drop_commentary && is_commentary(t);
                        let keep_lang = if has_matching_audio {
                            track_matches_langs(t, &langs) && !drop_for_commentary
                        } else {
                            !drop_for_commentary
                        };
                        let action = match &custom.audio_rule {
                            CustomAudioRule::DropAll => TrackAction::Drop,
                            CustomAudioRule::CopyAll => {
                                if drop_for_commentary {
                                    TrackAction::Drop
                                } else {
                                    TrackAction::Copy
                                }
                            }
                            CustomAudioRule::KeepPreferredCopyOnly => {
                                if keep_lang {
                                    TrackAction::Copy
                                } else {
                                    TrackAction::Drop
                                }
                            }
                            CustomAudioRule::KeepPreferredConvertDts {
                                target_codec,
                                bitrate_kbps,
                            } => {
                                if !keep_lang {
                                    TrackAction::Drop
                                } else if is_dts_codec(t) {
                                    let ch = audio_channels(t);
                                    let br = bitrate_kbps.map(|b| if ch <= 2 { b.min(384) } else { b });
                                    decisions.push(format!(
                                        "Input #{in_idx} Audio #{} ({}): DTS -> {:?} ({ch} ch).",
                                        t.index, t.codec_name, target_codec
                                    ));
                                    TrackAction::TranscodeAudio(AudioTranscodeSpec {
                                        target_codec: *target_codec,
                                        bitrate_kbps: br,
                                        channels: Some(ch),
                                        sample_rate_hz: Some(48000),
                                        speed_conversion: None,
                                    })
                                } else {
                                    TrackAction::Copy
                                }
                            }
                            CustomAudioRule::KeepPreferredConvertAll {
                                target_codec,
                                bitrate_kbps,
                            } => {
                                if !keep_lang {
                                    TrackAction::Drop
                                } else {
                                    let ch = audio_channels(t);
                                    let br = bitrate_kbps.map(|b| if ch <= 2 { b.min(384) } else { b });
                                    decisions.push(format!(
                                        "Input #{in_idx} Audio #{} ({}): convert -> {:?} ({ch} ch).",
                                        t.index, t.codec_name, target_codec
                                    ));
                                    TrackAction::TranscodeAudio(AudioTranscodeSpec {
                                        target_codec: *target_codec,
                                        bitrate_kbps: br,
                                        channels: Some(ch),
                                        sample_rate_hz: Some(48000),
                                        speed_conversion: None,
                                    })
                                }
                            }
                        };
                        let set_def = if matches!(action, TrackAction::Drop) {
                            None
                        } else if !assigned_default_audio && (track_is_lang(t, primary_lang) || !has_matching_audio) {
                            assigned_default_audio = true;
                            Some(true)
                        } else {
                            Some(false)
                        };
                        track_ops.push(base_op(in_idx, t.index, action, set_def, None));
                    }
                    TrackKind::Subtitle => {
                        let is_graphical = matches!(
                            &t.details,
                            TrackDetails::Subtitle(s) if s.is_graphical
                        );
                        let action = match &custom.subtitle_rule {
                            CustomSubtitleRule::DropAll => TrackAction::Drop,
                            CustomSubtitleRule::CopyAll => TrackAction::Copy,
                            CustomSubtitleRule::KeepPreferredCopyAll => {
                                if track_matches_langs(t, &langs) {
                                    TrackAction::Copy
                                } else {
                                    TrackAction::Drop
                                }
                            }
                            CustomSubtitleRule::KeepPreferredTextOnly => {
                                if track_matches_langs(t, &langs) && !is_graphical {
                                    TrackAction::Copy
                                } else {
                                    TrackAction::Drop
                                }
                            }
                            CustomSubtitleRule::KeepPreferredOcrGraphical {
                                target_format,
                                fix_common_errors,
                                engine,
                            } => {
                                if !track_matches_langs(t, &langs) {
                                    TrackAction::Drop
                                } else if is_graphical {
                                    decisions.push(format!(
                                        "Input #{in_idx} Subtitle #{}: OCR ({engine:?}) -> {target_format:?}.",
                                        t.index
                                    ));
                                    TrackAction::OcrSubtitle(SubtitleOcrSpec {
                                        target_format: *target_format,
                                        language: t.language.clone(),
                                        fix_common_errors: *fix_common_errors,
                                        engine: *engine,
                                        ..Default::default()
                                    })
                                } else {
                                    TrackAction::Copy
                                }
                            }
                        };
                        let forced = (!matches!(action, TrackAction::Drop)).then_some(t.is_forced);
                        track_ops.push(base_op(in_idx, t.index, action, forced, forced));
                    }
                    TrackKind::Chapters => {
                        let action = if custom.keep_chapters {
                            decisions.push(format!(
                                "Input #{in_idx} Chapters #{}: keep chapters.",
                                t.index
                            ));
                            TrackAction::Copy
                        } else {
                            TrackAction::Drop
                        };
                        track_ops.push(base_op(in_idx, t.index, action, None, None));
                    }
                    TrackKind::Attachment => {
                        let action = if custom.keep_attachments {
                            decisions.push(format!(
                                "Input #{in_idx} Attachment #{} ({}): keep attachment.",
                                t.index,
                                t.title.as_deref().unwrap_or(&t.codec_name)
                            ));
                            TrackAction::Copy
                        } else {
                            TrackAction::Drop
                        };
                        track_ops.push(base_op(in_idx, t.index, action, None, None));
                    }
                }
            }
        }

        let output = if custom.is_demux {
            let mut sidecars = Vec::new();
            for (in_idx, graph) in graphs.iter().enumerate() {
                for t in &graph.tracks {
                    let TrackDetails::Video(v) = &t.details else {
                        continue;
                    };
                    let dv = v.hdr.dolby_vision.as_ref();
                    if custom.demux_extract_rpu && dv.is_some() {
                        decisions.push(format!(
                            "Input #{in_idx} Video #{}: enabled DV RPU (.bin) sidecar extraction.",
                            t.index
                        ));
                        sidecars.push(DemuxSidecarSpec {
                            source_input_index: in_idx,
                            source_track_index: t.index,
                            kind: DemuxSidecarKind::DolbyVisionRpu {
                                convert_to_81: false,
                                crop_rpu: false,
                            },
                            filename_override: None,
                        });
                    }
                    if custom.demux_extract_bl && dv.is_some() {
                        decisions.push(format!(
                            "Input #{in_idx} Video #{}: enabled DV Base Layer (BL.hevc) extraction.",
                            t.index
                        ));
                        sidecars.push(DemuxSidecarSpec {
                            source_input_index: in_idx,
                            source_track_index: t.index,
                            kind: DemuxSidecarKind::DolbyVisionBaseLayer,
                            filename_override: None,
                        });
                    }
                    if custom.demux_extract_el
                        && dv.is_some_and(|d| d.profile == DolbyVisionProfile::Profile7)
                    {
                        decisions.push(format!(
                            "Input #{in_idx} Video #{}: enabled DV Enhancement Layer (EL.hevc) extraction.",
                            t.index
                        ));
                        sidecars.push(DemuxSidecarSpec {
                            source_input_index: in_idx,
                            source_track_index: t.index,
                            kind: DemuxSidecarKind::DolbyVisionEnhancementLayer,
                            filename_override: None,
                        });
                    }
                    if custom.demux_extract_hdr10_plus && v.hdr.has_hdr10_plus {
                        decisions.push(format!(
                            "Input #{in_idx} Video #{}: enabled HDR10+ (.json) sidecar extraction.",
                            t.index
                        ));
                        sidecars.push(DemuxSidecarSpec {
                            source_input_index: in_idx,
                            source_track_index: t.index,
                            kind: DemuxSidecarKind::Hdr10PlusJson,
                            filename_override: None,
                        });
                    }
                }
            }
            JobOutputMode::Demux {
                output_dir: options.output_path.clone(),
                filename_prefix: None,
                extract_chapters: custom.keep_chapters,
                extract_attachments: custom.keep_attachments,
                extract_rpu: false,
                extract_hdr10_plus: false,
                sidecars,
            }
        } else {
            let target_container = custom.target_container.unwrap_or(ContainerFormat::Matroska);
            JobOutputMode::Mux {
                output_path: ensure_output_extension(&options.output_path, target_container),
                target_container,
                title: graphs.first().and_then(|g| g.title.clone()),
                keep_chapters: custom.keep_chapters,
                keep_attachments: custom.keep_attachments,
                external_chapters_input: None,
                mp4_faststart: custom.mp4_faststart,
                mp4_dv_muxer: custom.mp4_dv_muxer,
            }
        };

        let spec = JobSpec {
            job_id: ScratchManager::generate_job_id(),
            inputs: graphs.iter().map(|g| g.path.clone()).collect(),
            output,
            scratch_dir: options.scratch_dir.clone(),
            track_ops,
            cleanup_policy: options.cleanup_policy.unwrap_or(CleanupPolicy::AlwaysDelete),
            verify_output: custom.verify_output && !custom.is_demux,
        };

        Ok(PresetApplyResult {
            preset_id: custom.id.clone(),
            job_spec: spec,
            decisions,
            warnings,
        })
    }

    /// Generates a complete `JobSpec` by applying the selected preset rules to the inspected `MediaGraph` inputs.
    pub fn apply_preset(
        preset_id: &str,
        graphs: &[MediaGraph],
        options: &PresetApplyOptions,
    ) -> Result<PresetApplyResult, PresetError> {
        if graphs.is_empty() {
            return Err(PresetError::NoInputs);
        }

        let langs: Vec<String> = if options.preferred_languages.is_empty() {
            vec!["eng".into()]
        } else {
            options
                .preferred_languages
                .iter()
                .map(|l| normalize_lang(l))
                .collect()
        };

        match preset_id {
            "universal_mp4_dv" => Ok(build_universal_mp4(graphs, options, &langs)),
            "audio_extract_eac3" => Ok(build_audio_only(
                preset_id,
                graphs,
                options,
                &langs,
                TargetAudioCodec::Eac3,
                Some(1536),
            )),
            "audio_extract_wav24" => Ok(build_audio_only(
                preset_id,
                graphs,
                options,
                &langs,
                TargetAudioCodec::WavS24le,
                None,
            )),
            "pure_demux_all" => Ok(build_pure_demux(graphs, options)),
            other => Err(PresetError::UnknownPreset(other.to_string())),
        }
    }
}

fn build_universal_mp4(
    graphs: &[MediaGraph],
    options: &PresetApplyOptions,
    langs: &[String],
) -> PresetApplyResult {
    let mut track_ops = Vec::new();
    let mut decisions = Vec::new();
    let warnings = Vec::new();

    for (in_idx, graph) in graphs.iter().enumerate() {
        let has_matching_audio = graph
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio && track_matches_langs(t, langs));

        for t in &graph.tracks {
            match t.kind {
                TrackKind::Video => {
                    let is_dv7 = matches!(
                        &t.details,
                        TrackDetails::Video(v)
                            if v.hdr
                                .dolby_vision
                                .as_ref()
                                .is_some_and(|dv| dv.profile == DolbyVisionProfile::Profile7)
                    );
                    let action = if is_dv7 {
                        decisions.push(format!(
                            "Input #{in_idx} Video #{}: DV Profile 7 -> Profile 8.1 for universal MP4.",
                            t.index
                        ));
                        TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 {
                            crop_rpu: true,
                            explicit_crop: None,
                        })
                    } else {
                        decisions.push(format!(
                            "Input #{in_idx} Video #{}: bit-exact copy to MP4.",
                            t.index
                        ));
                        TrackAction::Copy
                    };
                    track_ops.push(base_op(in_idx, t.index, action, Some(true), None));
                }
                TrackKind::Audio => {
                    let keep = if has_matching_audio {
                        track_matches_langs(t, langs) && !is_commentary(t)
                    } else {
                        !is_commentary(t)
                    };
                    if !keep {
                        track_ops.push(base_op(in_idx, t.index, TrackAction::Drop, None, None));
                        continue;
                    }
                    if is_mp4_safe_audio(t) {
                        decisions.push(format!(
                            "Input #{in_idx} Audio #{} ({}): MP4Box-compatible -> direct copy.",
                            t.index, t.codec_name
                        ));
                        track_ops.push(base_op(in_idx, t.index, TrackAction::Copy, None, None));
                    } else {
                        let ch = audio_channels(t);
                        let br = if ch <= 2 { 384 } else { 1536 };
                        decisions.push(format!(
                            "Input #{in_idx} Audio #{} ({}): non-standard in MP4 -> convert to E-AC3 {br} kbps.",
                            t.index, t.codec_name
                        ));
                        track_ops.push(base_op(
                            in_idx,
                            t.index,
                            TrackAction::TranscodeAudio(AudioTranscodeSpec {
                                target_codec: TargetAudioCodec::Eac3,
                                bitrate_kbps: Some(br),
                                channels: Some(ch),
                                sample_rate_hz: Some(48000),
                                speed_conversion: None,
                            }),
                            None,
                            None,
                        ));
                    }
                }
                TrackKind::Subtitle => {
                    if !track_matches_langs(t, langs) {
                        track_ops.push(base_op(in_idx, t.index, TrackAction::Drop, None, None));
                        continue;
                    }
                    let is_graphical = matches!(
                        &t.details,
                        TrackDetails::Subtitle(s) if s.is_graphical
                    );
                    if is_graphical {
                        decisions.push(format!(
                            "Input #{in_idx} Subtitle #{}: graphical subtitle unsupported in MP4 -> SRT OCR (PaddleOCR).",
                            t.index
                        ));
                        track_ops.push(base_op(
                            in_idx,
                            t.index,
                            TrackAction::OcrSubtitle(SubtitleOcrSpec {
                                target_format: TargetSubtitleFormat::Srt,
                                language: t.language.clone(),
                                fix_common_errors: true,
                                ..Default::default()
                            }),
                            None,
                            Some(t.is_forced),
                        ));
                    } else {
                        track_ops.push(base_op(in_idx, t.index, TrackAction::Copy, None, None));
                    }
                }
                TrackKind::Chapters => {
                    decisions.push(format!(
                        "Input #{in_idx} Chapters #{}: keep chapters.",
                        t.index
                    ));
                    track_ops.push(base_op(in_idx, t.index, TrackAction::Copy, None, None));
                }
                TrackKind::Attachment => {
                    track_ops.push(base_op(in_idx, t.index, TrackAction::Drop, None, None));
                }
            }
        }
    }

    let spec = JobSpec {
        job_id: ScratchManager::generate_job_id(),
        inputs: graphs.iter().map(|g| g.path.clone()).collect(),
        output: JobOutputMode::Mux {
            output_path: ensure_output_extension(&options.output_path, ContainerFormat::Mp4),
            target_container: ContainerFormat::Mp4,
            title: graphs.first().and_then(|g| g.title.clone()),
            keep_chapters: true,
            keep_attachments: false,
            external_chapters_input: None,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        },
        scratch_dir: options.scratch_dir.clone(),
        track_ops,
        cleanup_policy: options.cleanup_policy.unwrap_or(CleanupPolicy::AlwaysDelete),
        verify_output: true,
    };

    PresetApplyResult {
        preset_id: "universal_mp4_dv".into(),
        job_spec: spec,
        decisions,
        warnings,
    }
}

fn build_audio_only(
    preset_id: &str,
    graphs: &[MediaGraph],
    options: &PresetApplyOptions,
    langs: &[String],
    target_codec: TargetAudioCodec,
    bitrate_kbps: Option<u32>,
) -> PresetApplyResult {
    let mut track_ops = Vec::new();
    let mut decisions = Vec::new();
    let warnings = Vec::new();

    for (in_idx, graph) in graphs.iter().enumerate() {
        let has_matching = graph
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio && track_matches_langs(t, langs));

        for t in &graph.tracks {
            if t.kind != TrackKind::Audio {
                track_ops.push(base_op(in_idx, t.index, TrackAction::Drop, None, None));
                continue;
            }
            let keep = if has_matching {
                track_matches_langs(t, langs) && !is_commentary(t)
            } else {
                !is_commentary(t)
            };
            if !keep {
                track_ops.push(base_op(in_idx, t.index, TrackAction::Drop, None, None));
                continue;
            }
            let ch = audio_channels(t);
            let effective_br = bitrate_kbps.map(|b| if ch <= 2 { b.min(384) } else { b });
            decisions.push(format!(
                "Input #{in_idx} Audio #{} ({} {}): extract + convert to {:?} ({ch} ch).",
                t.index,
                t.language.as_deref().unwrap_or("und"),
                t.codec_name,
                target_codec
            ));
            track_ops.push(base_op(
                in_idx,
                t.index,
                TrackAction::TranscodeAudio(AudioTranscodeSpec {
                    target_codec,
                    bitrate_kbps: effective_br,
                    channels: Some(ch),
                    sample_rate_hz: Some(48000),
                    speed_conversion: None,
                }),
                None,
                None,
            ));
        }
    }

    let spec = JobSpec {
        job_id: ScratchManager::generate_job_id(),
        inputs: graphs.iter().map(|g| g.path.clone()).collect(),
        output: JobOutputMode::Demux {
            output_dir: options.output_path.clone(),
            filename_prefix: None,
            extract_chapters: false,
            extract_attachments: false,
            extract_rpu: false,
            extract_hdr10_plus: false,
            sidecars: Vec::new(),
        },
        scratch_dir: options.scratch_dir.clone(),
        track_ops,
        cleanup_policy: options.cleanup_policy.unwrap_or(CleanupPolicy::AlwaysDelete),
        verify_output: false,
    };

    PresetApplyResult {
        preset_id: preset_id.into(),
        job_spec: spec,
        decisions,
        warnings,
    }
}

fn build_pure_demux(graphs: &[MediaGraph], options: &PresetApplyOptions) -> PresetApplyResult {
    let mut track_ops = Vec::new();
    let mut decisions = Vec::new();

    for (in_idx, graph) in graphs.iter().enumerate() {
        for t in &graph.tracks {
            decisions.push(format!(
                "Input #{in_idx} [{:?}] #{} ({}): extract raw elementary stream.",
                t.kind, t.index, t.codec_name
            ));
            track_ops.push(base_op(in_idx, t.index, TrackAction::Copy, None, None));
        }
    }

    let mut sidecars = Vec::new();
    for (in_idx, graph) in graphs.iter().enumerate() {
        for t in &graph.tracks {
            let TrackDetails::Video(v) = &t.details else {
                continue;
            };
            if v.hdr.dolby_vision.is_some() {
                decisions.push(format!(
                    "Input #{in_idx} Video #{}: Dolby Vision detected -> enabled RPU.bin sidecar extraction.",
                    t.index
                ));
                sidecars.push(DemuxSidecarSpec {
                    source_input_index: in_idx,
                    source_track_index: t.index,
                    kind: DemuxSidecarKind::DolbyVisionRpu {
                        convert_to_81: false,
                        crop_rpu: false,
                    },
                    filename_override: None,
                });
            }
            if v.hdr.has_hdr10_plus {
                decisions.push(format!(
                    "Input #{in_idx} Video #{}: HDR10+ detected -> enabled hdr10plus.json sidecar extraction.",
                    t.index
                ));
                sidecars.push(DemuxSidecarSpec {
                    source_input_index: in_idx,
                    source_track_index: t.index,
                    kind: DemuxSidecarKind::Hdr10PlusJson,
                    filename_override: None,
                });
            }
        }
    }
    let extract_chapters = graphs.first().is_some_and(|g| !g.chapters.is_empty());
    let extract_attachments = graphs.first().is_some_and(|g| g.attachments_count > 0);

    let spec = JobSpec {
        job_id: ScratchManager::generate_job_id(),
        inputs: graphs.iter().map(|g| g.path.clone()).collect(),
        output: JobOutputMode::Demux {
            output_dir: options.output_path.clone(),
            filename_prefix: None,
            extract_chapters,
            extract_attachments,
            extract_rpu: false,
            extract_hdr10_plus: false,
            sidecars,
        },
        scratch_dir: options.scratch_dir.clone(),
        track_ops,
        cleanup_policy: options.cleanup_policy.unwrap_or(CleanupPolicy::AlwaysDelete),
        verify_output: false,
    };

    PresetApplyResult {
        preset_id: "pure_demux_all".into(),
        job_spec: spec,
        decisions,
        warnings: Vec::new(),
    }
}

fn resolve_custom_advanced_hdr_action(
    in_idx: usize,
    track: &Track,
    dolby_vision: &CustomDvRule,
    hdr10_plus: &CustomHdr10PlusRule,
    options: &PresetApplyOptions,
    decisions: &mut Vec<String>,
) -> TrackAction {
    let TrackDetails::Video(v) = &track.details else {
        return TrackAction::Copy;
    };
    let dv_info = v.hdr.dolby_vision.as_ref();
    let has_dv = dv_info.is_some();
    let has_h10p = v.hdr.has_hdr10_plus;

    if let CustomHdr10PlusRule::ConvertToDv81 {
        peak_source,
        drop_hdr10_plus_after,
    } = hdr10_plus
    {
        if has_h10p {
            decisions.push(format!(
                "Input #{in_idx} Video #{}: convert HDR10+ -> DV 8.1 (peak={peak_source:?}, drop_h10p={drop_hdr10_plus_after}).",
                track.index
            ));
            return TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
                dolby_vision: DvProcessingMode::Keep,
                hdr10_plus: Hdr10PlusProcessingMode::ConvertToDv81 {
                    peak_source: *peak_source,
                    drop_hdr10_plus_after: *drop_hdr10_plus_after,
                },
            });
        }
        return TrackAction::Copy;
    }

    let eff_dv = match dolby_vision {
        CustomDvRule::Keep => DvProcessingMode::Keep,
        CustomDvRule::Strip => {
            if has_dv {
                decisions.push(format!(
                    "Input #{in_idx} Video #{}: strip Dolby Vision -> HDR10.",
                    track.index
                ));
                DvProcessingMode::Strip
            } else {
                DvProcessingMode::Keep
            }
        }
        CustomDvRule::ConvertProfile {
            target_profile,
            crop_rpu,
        } => {
            let should_convert = match dv_info.map(|d| d.profile) {
                Some(DolbyVisionProfile::Profile7) => true,
                Some(DolbyVisionProfile::Profile8_1) => matches!(
                    target_profile,
                    DvConvertTargetProfile::Profile81PreserveMapping
                        | DvConvertTargetProfile::Profile7Mel
                        | DvConvertTargetProfile::Profile84Hlg
                ),
                Some(_) => true,
                None => false,
            };
            if should_convert {
                decisions.push(format!(
                    "Input #{in_idx} Video #{}: convert DV -> {target_profile:?} (crop_rpu={crop_rpu}).",
                    track.index
                ));
                DvProcessingMode::ConvertProfile {
                    target_profile: *target_profile,
                    crop_rpu: *crop_rpu,
                    explicit_crop: None,
                }
            } else {
                DvProcessingMode::Keep
            }
        }
        CustomDvRule::BakeDv7FelTo81 {
            backend,
            quality,
            preset,
            auto_crop,
            use_vs_resizer,
        } => {
            if let Some(dv) = dv_info.filter(|d| d.profile == DolbyVisionProfile::Profile7) {
                let is_mel = dv.enhancement_layer
                    == Some(nexusmuxer_protocol::EnhancementLayerType::Mel);
                if is_mel {
                    decisions.push(format!(
                        "Input #{in_idx} Video #{}: DV Profile 7 MEL detected -> lossless conversion to Profile 8.1.",
                        track.index
                    ));
                    DvProcessingMode::ConvertProfile {
                        target_profile: DvConvertTargetProfile::Profile81Lossless,
                        crop_rpu: *auto_crop,
                        explicit_crop: None,
                    }
                } else {
                    let resolved_backend = backend.unwrap_or_else(|| {
                        if let Some(hw) = options.hardware.as_ref() {
                            if hw.nvencc_available {
                                FelBakeEncoderBackend::NvEncC
                            } else if hw.qsvencc_available {
                                FelBakeEncoderBackend::QsvEncC
                            } else if hw.vceencc_available {
                                FelBakeEncoderBackend::VceEncC
                            } else {
                                FelBakeEncoderBackend::X265
                            }
                        } else {
                            FelBakeEncoderBackend::NvEncC
                        }
                    });
                    let resolved_device_id = resolved_backend.vendor().and_then(|vendor| {
                        options
                            .hardware
                            .as_ref()
                            .and_then(|hw| hw.find_gpu(vendor, None))
                            .map(|g| g.device_id)
                    });
                    let clamped_q = resolved_backend.quality_range().clamp(*quality);
                    decisions.push(format!(
                        "Input #{in_idx} Video #{}: DV Profile 7 FEL -> bake into Profile 8.1 via {resolved_backend:?} (Q={clamped_q}).",
                        track.index
                    ));
                    DvProcessingMode::BakeDv7FelTo81 {
                        backend: resolved_backend,
                        gpu_device_id: resolved_device_id,
                        quality: clamped_q,
                        preset: preset
                            .clone()
                            .or_else(|| Some(resolved_backend.default_preset().into())),
                        crop: if *auto_crop {
                            VideoCropMode::AutoHw
                        } else {
                            VideoCropMode::None
                        },
                        use_vs_resizer: *use_vs_resizer,
                    }
                }
            } else {
                DvProcessingMode::Keep
            }
        }
    };

    let eff_h10p = match hdr10_plus {
        CustomHdr10PlusRule::Keep => Hdr10PlusProcessingMode::Keep,
        CustomHdr10PlusRule::Strip => {
            if has_h10p {
                decisions.push(format!(
                    "Input #{in_idx} Video #{}: strip HDR10+ dynamic metadata.",
                    track.index
                ));
                Hdr10PlusProcessingMode::Strip
            } else {
                Hdr10PlusProcessingMode::Keep
            }
        }
        CustomHdr10PlusRule::ConvertToDv81 { .. } => unreachable!(),
    };

    if matches!(eff_dv, DvProcessingMode::Keep)
        && matches!(eff_h10p, Hdr10PlusProcessingMode::Keep)
    {
        TrackAction::Copy
    } else {
        TrackAction::ProcessHdr(HdrProcessingOp::Advanced {
            dolby_vision: eff_dv,
            hdr10_plus: eff_h10p,
        })
    }
}

fn base_op(
    source_input_index: usize,
    source_track_index: u32,
    action: TrackAction,
    set_default: Option<bool>,
    set_forced: Option<bool>,
) -> TrackOperation {
    TrackOperation {
        source_input_index,
        source_track_index,
        action,
        override_language: None,
        override_title: None,
        set_default,
        set_forced,
        set_flags: nexusmuxer_protocol::TrackFlagsOverride::default(),
        delay_ms_override: None,
        frame_rate_override: None,
        demux_filename_override: None,
    }
}

pub fn normalize_lang(raw: &str) -> String {
    let base = raw
        .trim()
        .to_ascii_lowercase()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_string();

    match base.as_str() {
        "it" | "ita" => "ita".into(),
        "en" | "eng" => "eng".into(),
        "fr" | "fra" | "fre" => "fra".into(),
        "de" | "deu" | "ger" => "deu".into(),
        "es" | "spa" => "spa".into(),
        "ja" | "jpn" => "jpn".into(),
        "ko" | "kor" => "kor".into(),
        "pt" | "por" => "por".into(),
        "ru" | "rus" => "rus".into(),
        "zh" | "zho" | "chi" => "zho".into(),
        other => other.to_string(),
    }
}

fn track_matches_langs(track: &Track, langs: &[String]) -> bool {
    let Some(lang) = track.language.as_deref() else {
        return false;
    };
    let norm = normalize_lang(lang);
    langs.iter().any(|l| l == &norm)
}

fn track_is_lang(track: &Track, target_norm: &str) -> bool {
    track
        .language
        .as_deref()
        .is_some_and(|l| normalize_lang(l) == target_norm)
}

fn is_commentary(track: &Track) -> bool {
    if track.flags.commentary {
        return true;
    }
    track.title.as_deref().is_some_and(|t| {
        let low = t.to_ascii_lowercase();
        low.contains("commentary") || low.contains("commento") || low.contains("director")
    })
}

fn is_dts_codec(track: &Track) -> bool {
    let low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    low.contains("dts")
}

fn is_mp4_safe_audio(track: &Track) -> bool {
    let low = format!("{} {}", track.codec_id, track.codec_name).to_ascii_lowercase();
    (low.contains("aac") || low.contains("ac3") || low.contains("ac-3") || low.contains("eac3") || low.contains("e-ac-3"))
        && !low.contains("truehd")
}

fn audio_channels(track: &Track) -> u8 {
    match &track.details {
        TrackDetails::Audio(a) if a.channels > 0 => a.channels,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexusmuxer_protocol::{
        AudioTrackDetails, DolbyVisionInfo, HdrInfo, SubtitleFormat, SubtitleTrackDetails,
        VideoTrackDetails,
    };

    fn remux_dv7_dts_graph() -> MediaGraph {
        MediaGraph {
            path: PathBuf::from("remux.mkv"),
            container: ContainerFormat::Matroska,
            file_size_bytes: 80_000_000_000,
            duration_ms: Some(7_200_000),
            overall_bitrate_bps: None,
            title: Some("Sample UHD Feature".into()),
            tracks: vec![
                Track {
                    index: 0,
                    container_track_id: Some(0),
                    ffprobe_stream_index: Some(0),
                    kind: TrackKind::Video,
                    codec_id: "V_MPEGH/ISO/HEVC".into(),
                    codec_name: "HEVC".into(),
                    language: Some("und".into()),
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Video(VideoTrackDetails {
                        width: 3840,
                        height: 2160,
                        frame_rate: None,
                        bit_depth: Some(10),
                        color_primaries: None,
                        transfer_characteristics: None,
                        matrix_coefficients: None,
                        hdr: HdrInfo {
                            is_hdr10: true,
                            dolby_vision: Some(DolbyVisionInfo {
                                profile: DolbyVisionProfile::Profile7,
                                codec_string: Some("dvhe.07.06".into()),
                                enhancement_layer: None,
                                has_rpu: true,
                                bl_signal_compatibility_id: Some(1),
                            }),
                            ..Default::default()
                        },
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 1,
                    container_track_id: Some(1),
                    ffprobe_stream_index: Some(1),
                    kind: TrackKind::Audio,
                    codec_id: "A_TRUEHD".into(),
                    codec_name: "TrueHD Atmos".into(),
                    language: Some("en".into()),
                    title: None,
                    is_default: true,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Audio(AudioTrackDetails {
                        channels: 8,
                        channel_layout: Some("7.1".into()),
                        sample_rate_hz: Some(48000),
                        is_lossless: true,
                        has_atmos: true,
                        has_dts_x: false,
                        dialnorm_db: None,
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 2,
                    container_track_id: Some(2),
                    ffprobe_stream_index: Some(2),
                    kind: TrackKind::Audio,
                    codec_id: "A_DTS".into(),
                    codec_name: "DTS-HD Master Audio".into(),
                    language: Some("it-IT".into()),
                    title: None,
                    is_default: false,
                    is_forced: false,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Audio(AudioTrackDetails {
                        channels: 6,
                        channel_layout: Some("5.1".into()),
                        sample_rate_hz: Some(48000),
                        is_lossless: true,
                        has_atmos: false,
                        has_dts_x: false,
                        dialnorm_db: None,
                    }),
                    mediainfo_text: None,
                },
                Track {
                    index: 3,
                    container_track_id: Some(3),
                    ffprobe_stream_index: Some(3),
                    kind: TrackKind::Subtitle,
                    codec_id: "S_HDMV/PGS".into(),
                    codec_name: "PGS".into(),
                    language: Some("ita".into()),
                    title: None,
                    is_default: false,
                    is_forced: true,
                    flags: nexusmuxer_protocol::TrackFlagsRfc9559::default(),
                    delay_ms: 0,
                    bitrate_bps: None,
                    details: TrackDetails::Subtitle(SubtitleTrackDetails {
                        is_graphical: true,
                        format: SubtitleFormat::Pgs,
                    }),
                    mediainfo_text: None,
                },
            ],
            chapters: vec![],
            attachments_count: 0,
            probe_warnings: vec![],
            mediainfo_general_text: None,
        }
    }

    #[test]
    fn universal_mp4_rewrites_mkv_extension_and_gpu_preset_is_removed() {
        let g = remux_dv7_dts_graph();
        let res = RuleEngine::apply_preset(
            "universal_mp4_dv",
            &[g.clone()],
            &PresetApplyOptions {
                output_path: PathBuf::from("movie_muxed.mkv"),
                preferred_languages: vec!["ita".into(), "eng".into()],
                scratch_dir: None,
                ..Default::default()
            },
        )
        .unwrap();

        match &res.job_spec.output {
            JobOutputMode::Mux {
                output_path,
                target_container,
                ..
            } => {
                assert_eq!(*target_container, ContainerFormat::Mp4);
                assert_eq!(output_path, &PathBuf::from("movie_muxed.mp4"));
            }
            other => panic!("Expected JobOutputMode::Mux, got {other:?}"),
        }

        assert!(!RuleEngine::is_builtin_id("gpu_compact_hevc_dv81"));
        assert!(!RuleEngine::list_presets()
            .iter()
            .any(|p| p.id == "gpu_compact_hevc_dv81"));
        assert!(matches!(
            RuleEngine::apply_preset(
                "gpu_compact_hevc_dv81",
                &[g],
                &PresetApplyOptions::default(),
            ),
            Err(PresetError::UnknownPreset(_))
        ));
    }

    #[test]
    fn fresh_store_has_only_four_builtins_and_custom_presets_work_when_saved() {
        let dir = std::env::temp_dir().join(format!(
            "nexmux_fresh_ut_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store = CustomPresetStore::with_dir(dir.clone());

        assert!(store.list_specs().is_empty());
        let all = RuleEngine::list_all_presets(&store);
        assert_eq!(all.len(), 4);
        assert!(all.iter().all(|p| !p.is_custom));
        assert!(!all.iter().any(|p| p.id == "smart_tv_dv81_mkv"));
        assert!(!all.iter().any(|p| p.id == "streaming_hdr10_clean_mkv"));
        assert!(!all.iter().any(|p| p.id == "gpu_compact_hevc_dv81"));

        let lg_spec = CustomPresetSpec {
            id: "smart_tv_dv81_mkv".into(),
            name: "Smart TV + Soundbar (MKV DV 8.1)".into(),
            description: "Smart TV + soundbar profile".into(),
            target_hint: ".mkv".into(),
            target_container: Some(ContainerFormat::Matroska),
            is_demux: false,
            preferred_languages: vec!["ita".into(), "eng".into()],
            video_rule: CustomVideoRule::ConvertDv7To81 { crop_rpu: true },
            audio_rule: CustomAudioRule::KeepPreferredConvertDts {
                target_codec: TargetAudioCodec::Eac3,
                bitrate_kbps: Some(1536),
            },
            subtitle_rule: CustomSubtitleRule::KeepPreferredOcrGraphical {
                target_format: TargetSubtitleFormat::Srt,
                fix_common_errors: true,
                engine: nexusmuxer_protocol::OcrEngineKind::PaddleOcr,
            },
            keep_chapters: true,
            keep_attachments: false,
            drop_commentary: true,
            verify_output: true,
            demux_extract_rpu: false,
            demux_extract_bl: false,
            demux_extract_el: false,
            demux_extract_hdr10_plus: false,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        let yt_spec = CustomPresetSpec {
            id: "streaming_hdr10_clean_mkv".into(),
            name: "4K Pure HDR10 (MKV without DV)".into(),
            description: "4K HDR10 streaming profile".into(),
            target_hint: ".mkv".into(),
            target_container: Some(ContainerFormat::Matroska),
            is_demux: false,
            preferred_languages: vec!["ita".into(), "eng".into()],
            video_rule: CustomVideoRule::StripDvToHdr10,
            audio_rule: CustomAudioRule::KeepPreferredConvertAll {
                target_codec: TargetAudioCodec::Aac,
                bitrate_kbps: Some(320),
            },
            subtitle_rule: CustomSubtitleRule::DropAll,
            keep_chapters: true,
            keep_attachments: false,
            drop_commentary: true,
            verify_output: true,
            demux_extract_rpu: false,
            demux_extract_bl: false,
            demux_extract_el: false,
            demux_extract_hdr10_plus: false,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };

        store.save(&lg_spec).unwrap();
        store.save(&yt_spec).unwrap();

        let g = remux_dv7_dts_graph();
        let res_lg = RuleEngine::apply_preset_with_store(
            "smart_tv_dv81_mkv",
            &[g.clone()],
            &PresetApplyOptions {
                output_path: PathBuf::from("out_lg.mp4"),
                preferred_languages: vec!["ita".into(), "eng".into()],
                scratch_dir: None,
                ..Default::default()
            },
            &store,
        )
        .unwrap();

        assert!(matches!(
            res_lg.job_spec.track_ops[0].action,
            TrackAction::ProcessHdr(HdrProcessingOp::ConvertDv7To81 { crop_rpu: true, .. })
        ));
        assert!(matches!(res_lg.job_spec.track_ops[1].action, TrackAction::Copy));
        assert!(matches!(
            res_lg.job_spec.track_ops[2].action,
            TrackAction::TranscodeAudio(AudioTranscodeSpec {
                target_codec: TargetAudioCodec::Eac3,
                bitrate_kbps: Some(1536),
                ..
            })
        ));
        assert!(matches!(
            res_lg.job_spec.track_ops[3].action,
            TrackAction::OcrSubtitle(_)
        ));
        if let JobOutputMode::Mux { output_path, .. } = &res_lg.job_spec.output {
            assert_eq!(output_path, &PathBuf::from("out_lg.mkv"));
        }

        let res_yt = RuleEngine::apply_preset_with_store(
            "streaming_hdr10_clean_mkv",
            &[g],
            &PresetApplyOptions {
                output_path: PathBuf::from("yt.mkv"),
                preferred_languages: vec!["ita".into()],
                scratch_dir: None,
                ..Default::default()
            },
            &store,
        )
        .unwrap();
        assert!(matches!(
            res_yt.job_spec.track_ops[0].action,
            TrackAction::ProcessHdr(HdrProcessingOp::StripDolbyVisionToHdr10)
        ));
        assert!(matches!(res_yt.job_spec.track_ops[3].action, TrackAction::Drop));

        assert!(store.delete("streaming_hdr10_clean_mkv").unwrap());
        assert!(store.get("streaming_hdr10_clean_mkv").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_preset_store_crud_and_apply() {
        let dir = std::env::temp_dir().join(format!(
            "nexmux_presets_ut_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store = CustomPresetStore::with_dir(dir.clone());

        let custom = CustomPresetSpec {
            id: "my_clean_mkv".into(),
            name: "Clean MKV Custom".into(),
            description: "Test custom preset".into(),
            target_hint: "MKV".into(),
            target_container: Some(ContainerFormat::Matroska),
            is_demux: false,
            preferred_languages: vec!["ita".into()],
            video_rule: CustomVideoRule::ConvertDv7To81 { crop_rpu: true },
            audio_rule: CustomAudioRule::KeepPreferredConvertDts {
                target_codec: TargetAudioCodec::Ac3,
                bitrate_kbps: Some(640),
            },
            subtitle_rule: CustomSubtitleRule::DropAll,
            keep_chapters: true,
            keep_attachments: false,
            drop_commentary: true,
            verify_output: true,
            demux_extract_rpu: false,
            demux_extract_bl: false,
            demux_extract_el: false,
            demux_extract_hdr10_plus: false,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };

        let info = store.save(&custom).expect("Saving custom preset should succeed");
        assert!(info.is_custom);
        assert_eq!(info.id, "my_clean_mkv");

        // Built-in presets are protected from overwriting
        let mut conflict = custom.clone();
        conflict.id = "universal_mp4_dv".into();
        assert!(matches!(store.save(&conflict), Err(PresetError::BuiltInImmutable(_))));

        let all = RuleEngine::list_all_presets(&store);
        assert!(all.iter().any(|p| p.id == "my_clean_mkv" && p.is_custom));

        let g = remux_dv7_dts_graph();
        let applied = RuleEngine::apply_preset_with_store(
            "my_clean_mkv",
            &[g],
            &PresetApplyOptions {
                output_path: PathBuf::from("out_custom.mkv"),
                preferred_languages: vec![],
                scratch_dir: None,
                ..Default::default()
            },
            &store,
        )
        .expect("Applying custom preset should succeed");
        assert!(matches!(applied.job_spec.track_ops[3].action, TrackAction::Drop));

        assert!(store.delete("my_clean_mkv").unwrap());
        assert!(store.get("my_clean_mkv").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_gpu_preset_resolves_vendor_backend_from_options() {
        let custom = CustomPresetSpec {
            id: "my_gpu_transcode".into(),
            name: "GPU Auto".into(),
            description: "Multi-vendor GPU preset".into(),
            target_hint: "MKV".into(),
            target_container: Some(ContainerFormat::Matroska),
            is_demux: false,
            preferred_languages: vec!["eng".into()],
            video_rule: CustomVideoRule::TranscodeGpu {
                backend: None,
                codec: nexusmuxer_protocol::TargetVideoCodec::Hevc,
                bit_depth: 10,
                quality: 20.0,
                preset: None,
                preserve_dynamic_hdr: true,
                auto_crop: true,
            },
            audio_rule: CustomAudioRule::CopyAll,
            subtitle_rule: CustomSubtitleRule::CopyAll,
            keep_chapters: true,
            keep_attachments: false,
            drop_commentary: false,
            verify_output: true,
            demux_extract_rpu: false,
            demux_extract_bl: false,
            demux_extract_el: false,
            demux_extract_hdr10_plus: false,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        assert!(custom_spec_to_info(&custom).requires_gpu);

        let g = remux_dv7_dts_graph();
        let res_intel = RuleEngine::apply_custom_preset(
            &custom,
            std::slice::from_ref(&g),
            &PresetApplyOptions {
                output_path: PathBuf::from("out_intel.mkv"),
                preferred_gpu_backend: Some(VideoEncoderBackend::QsvEncC),
                ..Default::default()
            },
        )
        .unwrap();
        match &res_intel.job_spec.track_ops[0].action {
            TrackAction::TranscodeVideo(v) => {
                assert_eq!(v.backend, VideoEncoderBackend::QsvEncC);
                assert_eq!(v.preset.as_deref(), Some("higher"));
                assert!(matches!(v.crop, VideoCropMode::AutoHw));
            }
            other => panic!("Expected TranscodeVideo, got {other:?}"),
        }

        let res_amd = RuleEngine::apply_custom_preset(
            &custom,
            &[g],
            &PresetApplyOptions {
                output_path: PathBuf::from("out_amd.mkv"),
                preferred_gpu_backend: Some(VideoEncoderBackend::VceEncC),
                ..Default::default()
            },
        )
        .unwrap();
        match &res_amd.job_spec.track_ops[0].action {
            TrackAction::TranscodeVideo(v) => {
                assert_eq!(v.backend, VideoEncoderBackend::VceEncC);
                assert_eq!(v.preset.as_deref(), Some("slow"));
            }
            other => panic!("Expected TranscodeVideo, got {other:?}"),
        }
    }

    #[test]
    fn custom_preset_validates_and_clamps_video_quality() {
        let dir = std::env::temp_dir().join(format!(
            "nexmux_preset_q_ut_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store = CustomPresetStore::with_dir(dir.clone());

        let base_preset = |video_rule: CustomVideoRule| CustomPresetSpec {
            id: "test_quality_preset".into(),
            name: "Quality Test".into(),
            description: "Validates quality bounds".into(),
            target_hint: "MKV".into(),
            target_container: Some(ContainerFormat::Matroska),
            is_demux: false,
            preferred_languages: vec!["eng".into()],
            video_rule,
            audio_rule: CustomAudioRule::CopyAll,
            subtitle_rule: CustomSubtitleRule::CopyAll,
            keep_chapters: true,
            keep_attachments: false,
            drop_commentary: false,
            verify_output: true,
            demux_extract_rpu: false,
            demux_extract_bl: false,
            demux_extract_el: false,
            demux_extract_hdr10_plus: false,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };

        // Reject out-of-range values
        assert!(matches!(
            store.save(&base_preset(CustomVideoRule::TranscodeGpu {
                backend: Some(VideoEncoderBackend::FfmpegCpu),
                codec: nexusmuxer_protocol::TargetVideoCodec::Hevc,
                bit_depth: 10,
                quality: 151.0,
                preset: None,
                preserve_dynamic_hdr: false,
                auto_crop: false,
            })),
            Err(PresetError::InvalidQuality { value: 151.0, min: 0.0, max: 51.0 })
        ));
        assert!(matches!(
            store.save(&base_preset(CustomVideoRule::TranscodeGpu {
                backend: Some(VideoEncoderBackend::NvEncC),
                codec: nexusmuxer_protocol::TargetVideoCodec::Av1,
                bit_depth: 10,
                quality: 64.0,
                preset: None,
                preserve_dynamic_hdr: false,
                auto_crop: false,
            })),
            Err(PresetError::InvalidQuality { value: 64.0, min: 0.0, max: 63.0 })
        ));
        assert!(matches!(
            store.save(&base_preset(CustomVideoRule::TranscodeGpu {
                backend: Some(VideoEncoderBackend::QsvEncC),
                codec: nexusmuxer_protocol::TargetVideoCodec::Hevc,
                bit_depth: 10,
                quality: 0.0,
                preset: None,
                preserve_dynamic_hdr: false,
                auto_crop: false,
            })),
            Err(PresetError::InvalidQuality { value: 0.0, min: 1.0, max: 51.0 })
        ));

        // Accept valid boundary values
        assert!(store
            .save(&base_preset(CustomVideoRule::TranscodeGpu {
                backend: Some(VideoEncoderBackend::FfmpegCpu),
                codec: nexusmuxer_protocol::TargetVideoCodec::Hevc,
                bit_depth: 10,
                quality: 0.0,
                preset: None,
                preserve_dynamic_hdr: false,
                auto_crop: false,
            }))
            .is_ok());
        assert!(store
            .save(&base_preset(CustomVideoRule::TranscodeGpu {
                backend: Some(VideoEncoderBackend::NvEncC),
                codec: nexusmuxer_protocol::TargetVideoCodec::Av1,
                bit_depth: 10,
                quality: 63.0,
                preset: None,
                preserve_dynamic_hdr: false,
                auto_crop: false,
            }))
            .is_ok());

        // Auto-backend AV1 quality=60 keeps 60 on NVEncC and clamps to 51 on QSVEncC
        let auto_av1 = base_preset(CustomVideoRule::TranscodeGpu {
            backend: None,
            codec: nexusmuxer_protocol::TargetVideoCodec::Av1,
            bit_depth: 10,
            quality: 60.0,
            preset: None,
            preserve_dynamic_hdr: false,
            auto_crop: false,
        });
        assert!(store.save(&auto_av1).is_ok());
        let g = remux_dv7_dts_graph();

        let res_nv = RuleEngine::apply_custom_preset(
            &auto_av1,
            std::slice::from_ref(&g),
            &PresetApplyOptions {
                output_path: PathBuf::from("out_nv.mkv"),
                preferred_gpu_backend: Some(VideoEncoderBackend::NvEncC),
                ..Default::default()
            },
        )
        .unwrap();
        match &res_nv.job_spec.track_ops[0].action {
            TrackAction::TranscodeVideo(v) => {
                assert!(matches!(v.rate_control, VideoRateControl::ConstantQuality { value } if value == 60.0));
            }
            other => panic!("Expected TranscodeVideo, got {other:?}"),
        }

        let res_qsv = RuleEngine::apply_custom_preset(
            &auto_av1,
            &[g],
            &PresetApplyOptions {
                output_path: PathBuf::from("out_qsv.mkv"),
                preferred_gpu_backend: Some(VideoEncoderBackend::QsvEncC),
                ..Default::default()
            },
        )
        .unwrap();
        match &res_qsv.job_spec.track_ops[0].action {
            TrackAction::TranscodeVideo(v) => {
                assert!(matches!(v.rate_control, VideoRateControl::ConstantQuality { value } if value == 51.0));
            }
            other => panic!("Expected TranscodeVideo, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
