#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Verdict produced by the Dolby Vision Profile 7 Enhancement Layer complexity detector (VID-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FelClassification {
    NotProfile7,
    Unknown,
    Mel,
    SimpleFel,
    ComplexFel,
}

/// Recommended workflow action derived from `DvFelAnalysis`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FelRecommendedAction {
    None,
    ConvertDv7To81,
    BakeDv7FelTo81,
}

/// Metrics collected for a single sampled window or logical chunk during FEL analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FelSamplePoint {
    pub timestamp_sec: Option<f64>,
    pub frame_count: usize,
    pub l1_min_nits: f64,
    pub l1_max_nits: f64,
    pub l1_avg_nits: f64,
    pub has_non_identity_mapping: bool,
    pub has_mmr_chroma: bool,
    pub has_active_nlq: bool,
    #[serde(default)]
    pub pixel_delta_max: Option<f64>,
    #[serde(default)]
    pub pixel_delta_avg: Option<f64>,
    pub is_complex: bool,
}

/// Result of inspecting a media file or HEVC/RPU stream for complex Dolby Vision FEL brightness/residual data.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DvFelAnalysis {
    pub path: PathBuf,
    pub source_profile: Option<u8>,
    pub el_type: Option<String>,
    pub classification: FelClassification,
    pub recommended_action: FelRecommendedAction,
    pub deep_scan: bool,
    pub pixel_verified: bool,
    pub total_frames_sampled: usize,
    pub bl_declared_peak_nits: Option<f64>,
    pub global_l1_max_nits: Option<f64>,
    pub peak_excess_nits: Option<f64>,
    pub has_non_identity_mapping: bool,
    pub has_mmr_chroma: bool,
    pub has_active_nlq: bool,
    #[serde(default)]
    pub max_pixel_delta: Option<f64>,
    pub samples: Vec<FelSamplePoint>,
    pub summary: String,
    pub warnings: Vec<String>,
}

/// Verdict produced by the static/fake Dolby Vision detector (VID-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FakeDvVerdict {
    GenuineDynamic,
    LikelyStaticOrFake,
    EmptyOrConstantL1,
    Unknown,
}

/// Assessment explaining whether a Dolby Vision RPU carries genuine dynamic metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FakeDvAssessment {
    pub verdict: FakeDvVerdict,
    pub scene_count: usize,
    pub total_frames: usize,
    pub l1_max_range_nits: f64,
    pub l1_avg_range_nits: f64,
    pub l1_min_range_nits: f64,
    pub l1_max_std_dev_nits: f64,
    pub unique_l1_max_values: usize,
    pub unique_l1_avg_values: usize,
    pub has_cmv40: bool,
    pub has_l2_trims: bool,
    pub has_l8_trims: bool,
    pub has_mapping_curves: bool,
    pub reasons: Vec<String>,
}

/// Aggregate L1 luminance statistics in both 12-bit PQ code values and linear nits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct L1SummaryStats {
    pub min_pq: u16,
    pub max_pq: u16,
    pub avg_pq: u16,
    pub min_nits: f64,
    pub max_nits: f64,
    pub avg_nits: f64,
    pub peak_99_nits: f64,
    pub peak_999_nits: f64,
    pub median_avg_nits: f64,
}

/// Downsampled L1 point for chart rendering in the GUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct L1PlotPoint {
    pub frame_start: usize,
    pub frame_end: usize,
    pub timestamp_sec: Option<f64>,
    pub min_pq: u16,
    pub max_pq: u16,
    pub avg_pq: u16,
    pub min_nits: f64,
    pub max_nits: f64,
    pub avg_nits: f64,
    pub is_scene_cut: bool,
}

/// Downsampled L2 (CMv2.9) or L8 (CMv4.0) creative trim point for a specific target display peak.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TrimPlotPoint {
    pub frame_start: usize,
    pub frame_end: usize,
    pub timestamp_sec: Option<f64>,
    pub target_nits: u32,
    pub lift: i32,
    pub gain: i32,
    pub gamma: i32,
    pub saturation: i32,
    pub chroma_weight: i32,
    pub ms_weight: i32,
    #[serde(default)]
    pub mid_contrast: Option<i32>,
    #[serde(default)]
    pub clip_trim: Option<i32>,
}

/// Min/max/mean summary for a single trim control channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TrimChannelStats {
    pub min: i32,
    pub max: i32,
    pub mean: f64,
    pub is_constant: bool,
}

/// Aggregate L2 or L8 trim statistics for one target peak luminance (e.g. 100, 600, 1000 nits).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TrimAggregateSummary {
    pub target_nits: u32,
    pub sample_count: usize,
    pub lift: TrimChannelStats,
    pub gain: TrimChannelStats,
    pub gamma: TrimChannelStats,
    pub saturation: TrimChannelStats,
    pub chroma_weight: TrimChannelStats,
    pub ms_weight: TrimChannelStats,
    #[serde(default)]
    pub mid_contrast: Option<TrimChannelStats>,
    #[serde(default)]
    pub clip_trim: Option<TrimChannelStats>,
}

/// Dominant Level 5 active area offset summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct L5ActiveAreaSummary {
    pub left: u16,
    pub right: u16,
    pub top: u16,
    pub bottom: u16,
    pub frame_count: usize,
    pub has_variable_crops: bool,
}

/// Distinct Level 6 static HDR10 fallback metadata entry found across frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct L6StaticMetadataEntry {
    pub max_display_mastering_luminance: u16,
    pub min_display_mastering_luminance: u16,
    pub max_content_light_level: u16,
    pub max_frame_average_light_level: u16,
    pub frame_count: usize,
}

/// Comprehensive diagnostics extracted from a Dolby Vision binary RPU stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DolbyVisionRpuStats {
    pub profile: Option<u8>,
    pub sub_profile: Option<String>,
    pub el_type: Option<String>,
    pub cm_version: String,
    pub bl_bit_depth: u8,
    pub el_bit_depth: Option<u8>,
    pub vdr_bit_depth: u8,
    pub total_frames: usize,
    pub scene_count: usize,
    pub scene_cut_frames: Vec<usize>,
    pub source_min_pq: u16,
    pub source_max_pq: u16,
    pub source_min_nits: f64,
    pub source_max_nits: f64,
    pub has_non_identity_mapping: bool,
    pub has_mmr_chroma: bool,
    pub has_active_nlq: bool,
    pub l1_summary: Option<L1SummaryStats>,
    pub l1_plot: Vec<L1PlotPoint>,
    pub l2_targets_nits: Vec<u32>,
    pub l2_summaries: Vec<TrimAggregateSummary>,
    pub l2_plot: Vec<TrimPlotPoint>,
    pub l8_targets_nits: Vec<u32>,
    pub l8_summaries: Vec<TrimAggregateSummary>,
    pub l8_plot: Vec<TrimPlotPoint>,
    pub l5_summary: Option<L5ActiveAreaSummary>,
    pub l6_entries: Vec<L6StaticMetadataEntry>,
    pub l9_primaries: Vec<String>,
    pub l11_content_types: Vec<String>,
    pub fake_dv: FakeDvAssessment,
}

/// Downsampled HDR10+ dynamic metadata point for chart rendering.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Hdr10PlusPlotPoint {
    pub frame_start: usize,
    pub frame_end: usize,
    pub timestamp_sec: Option<f64>,
    pub max_scl_nits: f64,
    pub avg_nits: f64,
    #[serde(default)]
    pub distribution_99_nits: Option<f64>,
    pub is_scene_cut: bool,
}

/// Aggregate diagnostics extracted from an HDR10+ JSON stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Hdr10PlusStats {
    pub total_frames: usize,
    pub scene_count: usize,
    pub max_scl_peak_nits: f64,
    pub avg_nits: f64,
    pub max_scl_range_nits: f64,
    pub is_likely_static: bool,
    pub plot: Vec<Hdr10PlusPlotPoint>,
}

/// Combined dynamic HDR diagnostics returned by `inspect_dynamic_hdr_stats` (VID-02).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DynamicHdrStats {
    pub path: PathBuf,
    pub fps: Option<f64>,
    pub duration_sec: Option<f64>,
    pub dovi_rpu: Option<DolbyVisionRpuStats>,
    pub hdr10_plus: Option<Hdr10PlusStats>,
    pub warnings: Vec<String>,
}

/// Static mastering and light level metadata overrides for Dolby Vision Level 6.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct L6MetadataOverride {
    pub max_display_mastering_luminance: u16,
    pub min_display_mastering_luminance: u16,
    pub max_content_light_level: u16,
    pub max_frame_average_light_level: u16,
}

/// Declarative edit request for the RPU Metadata Studio (`dovi_tool editor`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RpuStudioEditSpec {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    /// Optional profile conversion mode (0 = parse/keep, 2 = P8.1, 3 = P5->8.1).
    #[serde(default)]
    pub mode: Option<u8>,
    #[serde(default)]
    pub remove_cmv4: bool,
    #[serde(default)]
    pub remove_mapping: bool,
    #[serde(default)]
    pub crop_l5: bool,
    #[serde(default)]
    pub drop_l5: bool,
    #[serde(default)]
    pub source_rpu_for_levels: Option<PathBuf>,
    #[serde(default)]
    pub copy_rpu_levels: Vec<u8>,
    #[serde(default)]
    pub allow_cmv4_transfer: bool,
    #[serde(default)]
    pub add_cmv4_default_metadata: bool,
    #[serde(default)]
    pub l6: Option<L6MetadataOverride>,
    /// Mastering display primaries enum name accepted by `dovi_tool` (e.g. "DCIP3D65", "BT2020").
    #[serde(default)]
    pub l9_primaries: Option<String>,
    #[serde(default)]
    pub l11_content_type: Option<u8>,
}

/// Compact metadata snapshot used for before/after comparison in the RPU Studio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RpuCompactSummary {
    pub profile: Option<u8>,
    pub el_type: Option<String>,
    pub cm_version: String,
    pub total_frames: usize,
    pub scene_count: usize,
    pub l5_left: Option<u16>,
    pub l5_right: Option<u16>,
    pub l5_top: Option<u16>,
    pub l5_bottom: Option<u16>,
    pub l6_max_dml: Option<u16>,
    pub l6_min_dml: Option<u16>,
    pub l6_max_cll: Option<u16>,
    pub l6_max_fall: Option<u16>,
    pub l9_primaries: Vec<String>,
    pub l11_content_type: Option<String>,
    pub has_l2_trims: bool,
    pub has_l8_trims: bool,
}

/// Result returned after applying RPU Metadata Studio edits atomically.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RpuEditResult {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub output_size_bytes: u64,
    pub before: RpuCompactSummary,
    pub after: RpuCompactSummary,
    pub changes_applied: Vec<String>,
    pub warnings: Vec<String>,
}

/// Chart type supported by `export_dynamic_hdr_plot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DynamicHdrPlotKind {
    DoviL1,
    DoviL2,
    DoviL8,
    Hdr10Plus,
}

/// Result returned after exporting a high-resolution dynamic HDR plot PNG.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DynamicHdrPlotExportResult {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub plot_kind: DynamicHdrPlotKind,
    pub file_size_bytes: u64,
    pub warnings: Vec<String>,
}
