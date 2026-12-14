use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fmt::Write as _;
use std::fs;
use std::os::raw::c_char;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr;

use flowjoish_core::{
    BitMask, ChannelTransform, Command, CommandLog, CompensationMatrix, JsonValue, PopulationStats,
    ReplayEnvironment, SampleAnalysisProfile, SampleFrame, StableHasher, WorkspaceState,
    apply_sample_analysis, compute_population_stats_table,
};
use flowjoish_fcs::{
    FcsAcquisitionMetadata, FcsChannel, FcsFile, parse as parse_fcs,
    parse_data_sets as parse_fcs_data_sets,
};

#[derive(Clone, Debug)]
struct DesktopSampleInfo {
    display_name: String,
    source_path: Option<String>,
    source_data_set_index: usize,
    group_label: String,
    metadata: SampleMetadata,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SampleMetadata {
    treatment: String,
    timepoint: String,
    donor: String,
    replicate: String,
    plate: String,
    well: String,
    control_role: String,
    operator: String,
    cytometer: String,
    panel: String,
}

#[derive(Clone, Debug)]
struct DesktopSampleArtifact {
    raw_sample: SampleFrame,
    compensation: Option<CompensationMatrix>,
    acquisition: FcsAcquisitionMetadata,
    /// Display transforms a sample opens with before any analysis action.
    /// Derived from the FCS file itself (log-amplified `$PnE` channels open on
    /// a log axis, as in CellQuest and FlowJo), so it is recomputed identically
    /// whenever the source file is re-read and needs no workspace storage.
    default_transforms: BTreeMap<String, ChannelTransform>,
}

/// Channels recorded with log amplifiers (`$PnE` with `f1 > 0` on integer
/// data) open on a signed-log10 axis; every other channel opens linear.
/// Their decoded values are always >= 1, so signed log10 is exact for them.
/// `sample_channels` are the sample's (de-duplicated) channel names in FCS
/// parameter order.
fn default_display_transforms(
    channels: &[FcsChannel],
    data_type: char,
    sample_channels: &[String],
) -> BTreeMap<String, ChannelTransform> {
    channels
        .iter()
        .zip(sample_channels)
        .filter(|(channel, _)| channel.uses_log_amplification(data_type))
        .map(|(_, name)| (name.clone(), ChannelTransform::SignedLog10))
        .collect()
}

#[derive(Clone, Debug, Default)]
struct AssayWorkflowReadinessAccumulator {
    name: String,
    sample_count: usize,
    compatible_sample_count: usize,
    partial_sample_count: usize,
    missing_sample_count: usize,
    samples: Vec<JsonValue>,
}

#[derive(Clone, Debug, PartialEq)]
struct PopulationComparisonRow {
    sample_id: String,
    display_name: String,
    source_path: Option<String>,
    group_label: String,
    metadata: SampleMetadata,
    is_active_sample: bool,
    status: String,
    matched_events: Option<usize>,
    parent_events: Option<usize>,
    frequency_of_all: Option<f64>,
    frequency_of_parent: Option<f64>,
    delta_frequency_of_all: Option<f64>,
    delta_frequency_of_parent: Option<f64>,
    derived_metric_status: String,
    derived_metric_value: Option<f64>,
    derived_metric_delta_value: Option<f64>,
    derived_metric_message: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct PopulationComparisonSnapshot {
    population_key: String,
    population_id: String,
    active_group_label: String,
    rows: Vec<PopulationComparisonRow>,
}

#[derive(Clone, Debug, PartialEq)]
struct PopulationGroupSummaryRow {
    group_label: String,
    is_active_group: bool,
    sample_count: usize,
    available_sample_count: usize,
    missing_sample_count: usize,
    derived_metric_available_sample_count: usize,
    derived_metric_unavailable_sample_count: usize,
    total_matched_events: usize,
    total_parent_events: usize,
    mean_frequency_of_all: Option<f64>,
    mean_frequency_of_parent: Option<f64>,
    delta_mean_frequency_of_all: Option<f64>,
    delta_mean_frequency_of_parent: Option<f64>,
    mean_derived_metric_value: Option<f64>,
    delta_mean_derived_metric_value: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
enum DerivedMetricDefinition {
    PositiveFraction {
        channel: String,
        threshold: f64,
    },
    MedianSignal {
        channel: String,
    },
    GeometricMeanSignal {
        channel: String,
    },
    StainIndex {
        channel: String,
        negative_population: String,
    },
    MeanRatio {
        numerator_channel: String,
        denominator_channel: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct DerivedMetricEvaluation {
    status: String,
    value: Option<f64>,
    message: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum AnalysisAction {
    SetCompensationEnabled {
        sample_id: String,
        enabled: bool,
    },
    SetCompensationOverride {
        sample_id: String,
        matrix: CompensationMatrix,
    },
    ClearCompensationOverride {
        sample_id: String,
    },
    SetChannelTransform {
        sample_id: String,
        channel: String,
        transform: ChannelTransform,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SampleAnalysisState {
    profile: SampleAnalysisProfile,
    compensation_override: Option<CompensationMatrix>,
}

impl SampleAnalysisState {
    fn effective_compensation<'a>(
        &'a self,
        parsed_compensation: Option<&'a CompensationMatrix>,
    ) -> Option<&'a CompensationMatrix> {
        self.compensation_override.as_ref().or(parsed_compensation)
    }

    fn compensation_override_active(&self) -> bool {
        self.compensation_override.is_some()
    }
}

/// Compensated-but-untransformed sample (gating input and statistics scale)
/// and the display sample (compensated, then per-channel transforms applied).
fn analysis_frames(
    raw_sample: &SampleFrame,
    compensation: Option<&CompensationMatrix>,
    profile: &SampleAnalysisProfile,
) -> Result<(SampleFrame, SampleFrame), String> {
    let compensation_only = SampleAnalysisProfile {
        compensation_enabled: profile.compensation_enabled,
        transforms: BTreeMap::new(),
    };
    let compensated = apply_sample_analysis(raw_sample, compensation, &compensation_only)
        .map_err(|error| error.to_string())?;
    let transforms_only = SampleAnalysisProfile {
        compensation_enabled: false,
        transforms: profile.transforms.clone(),
    };
    let display = apply_sample_analysis(&compensated, None, &transforms_only)
        .map_err(|error| error.to_string())?;
    Ok((compensated, display))
}

/// Replay environment that evaluates gates on compensated linear values.
/// Bound gates apply their own transforms; legacy unbound gates fall back to
/// the sample's current profile, exactly as before transform binding.
fn gating_environment(
    compensated: &SampleFrame,
    profile: &SampleAnalysisProfile,
) -> Result<ReplayEnvironment, String> {
    let mut environment = ReplayEnvironment::new();
    environment
        .insert_sample_with_profile(compensated.clone(), profile.clone())
        .map_err(|error| error.to_string())?;
    Ok(environment)
}

struct SampleReplay {
    compensated: SampleFrame,
    display: SampleFrame,
    analysis_state: SampleAnalysisState,
    state: WorkspaceState,
    execution_hash: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct AnalysisActionRecord {
    sequence: u64,
    previous_hash: Option<u64>,
    action_hash: u64,
    action: AnalysisAction,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct AnalysisActionLog {
    records: Vec<AnalysisActionRecord>,
}

#[derive(Clone, Debug, PartialEq)]
enum ViewAction {
    ResetPlotView {
        sample_id: String,
        plot_id: String,
    },
    FocusPlotPopulation {
        sample_id: String,
        plot_id: String,
        population_id: String,
        padding_fraction: f64,
    },
    ScalePlotView {
        sample_id: String,
        plot_id: String,
        factor: f64,
    },
    PanPlotView {
        sample_id: String,
        plot_id: String,
        x_delta: f64,
        y_delta: f64,
    },
    SetPlotViewRange {
        sample_id: String,
        plot_id: String,
        x_min: f64,
        x_max: f64,
        y_min: f64,
        y_max: f64,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct ViewActionRecord {
    sequence: u64,
    previous_hash: Option<u64>,
    action_hash: u64,
    action: ViewAction,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ViewActionLog {
    records: Vec<ViewActionRecord>,
}

#[derive(Clone, Debug, PartialEq)]
struct PlotRangeState {
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
    summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlotKind {
    Scatter,
    Histogram,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PlotSpec {
    id: String,
    title: String,
    kind: PlotKind,
    x_channel: String,
    y_channel: Option<String>,
}

impl DerivedMetricDefinition {
    fn label(&self) -> String {
        match self {
            Self::PositiveFraction { channel, threshold } => {
                format!("Positive fraction: {channel} >= {threshold:.2}")
            }
            Self::MedianSignal { channel } => format!("Median signal: {channel}"),
            Self::GeometricMeanSignal { channel } => format!("gMFI signal: {channel}"),
            Self::StainIndex {
                channel,
                negative_population,
            } => {
                let background = if negative_population == "__all__" {
                    "All Events"
                } else {
                    negative_population.as_str()
                };
                format!("Stain index: {channel} vs {background}")
            }
            Self::MeanRatio {
                numerator_channel,
                denominator_channel,
            } => format!("Mean ratio: {numerator_channel} / {denominator_channel}"),
        }
    }

    fn kind_name(&self) -> &'static str {
        match self {
            Self::PositiveFraction { .. } => "positive_fraction",
            Self::MedianSignal { .. } => "median_signal",
            Self::GeometricMeanSignal { .. } => "geometric_mean_signal",
            Self::StainIndex { .. } => "stain_index",
            Self::MeanRatio { .. } => "mean_ratio",
        }
    }

    fn stable_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        hasher.update_str(&self.to_json_value().stringify_canonical());
        hasher.finish_u64()
    }

    fn to_json_value(&self) -> JsonValue {
        match self {
            Self::PositiveFraction { channel, threshold } => JsonValue::object([
                ("kind", JsonValue::String(self.kind_name().to_string())),
                ("label", JsonValue::String(self.label())),
                ("channel", JsonValue::String(channel.clone())),
                ("threshold", JsonValue::Number(*threshold)),
            ]),
            Self::MedianSignal { channel } => JsonValue::object([
                ("kind", JsonValue::String(self.kind_name().to_string())),
                ("label", JsonValue::String(self.label())),
                ("channel", JsonValue::String(channel.clone())),
            ]),
            Self::GeometricMeanSignal { channel } => JsonValue::object([
                ("kind", JsonValue::String(self.kind_name().to_string())),
                ("label", JsonValue::String(self.label())),
                ("channel", JsonValue::String(channel.clone())),
            ]),
            Self::StainIndex {
                channel,
                negative_population,
            } => JsonValue::object([
                ("kind", JsonValue::String(self.kind_name().to_string())),
                ("label", JsonValue::String(self.label())),
                ("channel", JsonValue::String(channel.clone())),
                (
                    "negative_population",
                    JsonValue::String(negative_population.clone()),
                ),
            ]),
            Self::MeanRatio {
                numerator_channel,
                denominator_channel,
            } => JsonValue::object([
                ("kind", JsonValue::String(self.kind_name().to_string())),
                ("label", JsonValue::String(self.label())),
                (
                    "numerator_channel",
                    JsonValue::String(numerator_channel.clone()),
                ),
                (
                    "denominator_channel",
                    JsonValue::String(denominator_channel.clone()),
                ),
            ]),
        }
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let kind = value
            .get("kind")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "derived metric is missing kind".to_string())?;
        match kind {
            "positive_fraction" => {
                let channel = value
                    .get("channel")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        "positive_fraction derived metric is missing channel".to_string()
                    })?
                    .to_string();
                let threshold = value
                    .get("threshold")
                    .and_then(JsonValue::as_f64)
                    .ok_or_else(|| {
                        "positive_fraction derived metric is missing threshold".to_string()
                    })?;
                if !threshold.is_finite() {
                    return Err("positive_fraction threshold must be finite".to_string());
                }
                Ok(Self::PositiveFraction { channel, threshold })
            }
            "median_signal" => {
                let channel = value
                    .get("channel")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "median_signal derived metric is missing channel".to_string())?
                    .to_string();
                Ok(Self::MedianSignal { channel })
            }
            "geometric_mean_signal" => {
                let channel = value
                    .get("channel")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        "geometric_mean_signal derived metric is missing channel".to_string()
                    })?
                    .to_string();
                Ok(Self::GeometricMeanSignal { channel })
            }
            "stain_index" => {
                let channel = value
                    .get("channel")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "stain_index derived metric is missing channel".to_string())?
                    .to_string();
                let negative_population = value
                    .get("negative_population")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        "stain_index derived metric is missing negative_population".to_string()
                    })?
                    .to_string();
                if negative_population.trim().is_empty() {
                    return Err(
                        "stain_index derived metric negative_population cannot be empty"
                            .to_string(),
                    );
                }
                Ok(Self::StainIndex {
                    channel,
                    negative_population,
                })
            }
            "mean_ratio" => {
                let numerator_channel = value
                    .get("numerator_channel")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        "mean_ratio derived metric is missing numerator_channel".to_string()
                    })?
                    .to_string();
                let denominator_channel = value
                    .get("denominator_channel")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        "mean_ratio derived metric is missing denominator_channel".to_string()
                    })?
                    .to_string();
                Ok(Self::MeanRatio {
                    numerator_channel,
                    denominator_channel,
                })
            }
            other => Err(format!("unknown derived metric kind '{other}'")),
        }
    }
}

impl SampleMetadata {
    const FIELDS: [&'static str; 10] = [
        "treatment",
        "timepoint",
        "donor",
        "replicate",
        "plate",
        "well",
        "control_role",
        "operator",
        "cytometer",
        "panel",
    ];

    fn from_acquisition(acquisition: &FcsAcquisitionMetadata) -> Self {
        Self {
            donor: acquisition.sample_id.clone().unwrap_or_default(),
            plate: acquisition.plate_id.clone().unwrap_or_default(),
            well: acquisition.well_id.clone().unwrap_or_default(),
            operator: acquisition.operator.clone().unwrap_or_default(),
            cytometer: acquisition.cytometer.clone().unwrap_or_default(),
            panel: acquisition.experiment.clone().unwrap_or_default(),
            ..Default::default()
        }
        .normalized()
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "sample metadata must be an object".to_string())?;
        let text = |field: &'static str| -> Result<String, String> {
            match object.get(field) {
                Some(JsonValue::Null) | None => Ok(String::new()),
                Some(JsonValue::String(text)) => Ok(normalize_metadata_text(text)),
                _ => Err(format!("sample metadata field '{field}' must be a string")),
            }
        };
        Ok(Self {
            treatment: text("treatment")?,
            timepoint: text("timepoint")?,
            donor: text("donor")?,
            replicate: text("replicate")?,
            plate: text("plate")?,
            well: text("well")?,
            control_role: text("control_role")?,
            operator: text("operator")?,
            cytometer: text("cytometer")?,
            panel: text("panel")?,
        })
    }

    fn to_json_value(&self) -> JsonValue {
        JsonValue::object([
            ("treatment", JsonValue::String(self.treatment.clone())),
            ("timepoint", JsonValue::String(self.timepoint.clone())),
            ("donor", JsonValue::String(self.donor.clone())),
            ("replicate", JsonValue::String(self.replicate.clone())),
            ("plate", JsonValue::String(self.plate.clone())),
            ("well", JsonValue::String(self.well.clone())),
            ("control_role", JsonValue::String(self.control_role.clone())),
            ("operator", JsonValue::String(self.operator.clone())),
            ("cytometer", JsonValue::String(self.cytometer.clone())),
            ("panel", JsonValue::String(self.panel.clone())),
        ])
    }

    fn normalized(self) -> Self {
        Self {
            treatment: normalize_metadata_text(&self.treatment),
            timepoint: normalize_metadata_text(&self.timepoint),
            donor: normalize_metadata_text(&self.donor),
            replicate: normalize_metadata_text(&self.replicate),
            plate: normalize_metadata_text(&self.plate),
            well: normalize_metadata_text(&self.well),
            control_role: normalize_metadata_text(&self.control_role),
            operator: normalize_metadata_text(&self.operator),
            cytometer: normalize_metadata_text(&self.cytometer),
            panel: normalize_metadata_text(&self.panel),
        }
    }

    fn stable_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        for value in self.csv_values() {
            hasher.update_str(value);
        }
        hasher.finish_u64()
    }

    fn csv_values(&self) -> [&str; 10] {
        [
            &self.treatment,
            &self.timepoint,
            &self.donor,
            &self.replicate,
            &self.plate,
            &self.well,
            &self.control_role,
            &self.operator,
            &self.cytometer,
            &self.panel,
        ]
    }
}

impl AnalysisAction {
    fn kind(&self) -> &'static str {
        match self {
            Self::SetCompensationEnabled { .. } => "set_compensation_enabled",
            Self::SetCompensationOverride { .. } => "set_compensation_override",
            Self::ClearCompensationOverride { .. } => "clear_compensation_override",
            Self::SetChannelTransform { .. } => "set_channel_transform",
        }
    }

    fn sample_id(&self) -> &str {
        match self {
            Self::SetCompensationEnabled { sample_id, .. }
            | Self::SetCompensationOverride { sample_id, .. }
            | Self::ClearCompensationOverride { sample_id, .. }
            | Self::SetChannelTransform { sample_id, .. } => sample_id,
        }
    }

    fn stable_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        hasher.update_str(&self.to_json_value().stringify_canonical());
        hasher.finish_u64()
    }

    fn to_json_value(&self) -> JsonValue {
        match self {
            Self::SetCompensationEnabled { sample_id, enabled } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("enabled", JsonValue::Bool(*enabled)),
            ]),
            Self::SetCompensationOverride { sample_id, matrix } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("matrix", compensation_matrix_json(matrix)),
            ]),
            Self::ClearCompensationOverride { sample_id } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
            ]),
            Self::SetChannelTransform {
                sample_id,
                channel,
                transform,
            } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("channel", JsonValue::String(channel.clone())),
                ("transform", transform_json(transform)),
            ]),
        }
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let kind = required_json_string(value, "kind")?;
        match kind {
            "set_compensation_enabled" => Ok(Self::SetCompensationEnabled {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
                enabled: required_json_bool(value, "enabled")?,
            }),
            "set_compensation_override" => {
                let matrix = match value.get("matrix_text").and_then(JsonValue::as_str) {
                    Some(matrix_text) => parse_compensation_override_text(matrix_text)?,
                    None => parse_compensation_matrix_json(
                        value
                            .get("matrix")
                            .ok_or_else(|| "missing field 'matrix'".to_string())?,
                    )?,
                };
                Ok(Self::SetCompensationOverride {
                    sample_id: required_json_string(value, "sample_id")?.to_string(),
                    matrix,
                })
            }
            "clear_compensation_override" => Ok(Self::ClearCompensationOverride {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
            }),
            "set_channel_transform" => Ok(Self::SetChannelTransform {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
                channel: required_json_string(value, "channel")?.to_string(),
                transform: parse_transform_json(
                    value
                        .get("transform")
                        .ok_or_else(|| "missing field 'transform'".to_string())?,
                )?,
            }),
            other => Err(format!("unknown analysis action kind '{other}'")),
        }
    }
}

impl AnalysisActionLog {
    fn new() -> Self {
        Self::default()
    }

    fn len(&self) -> usize {
        self.records.len()
    }

    fn records(&self) -> &[AnalysisActionRecord] {
        &self.records
    }

    fn append(&mut self, action: AnalysisAction) -> &AnalysisActionRecord {
        let sequence = self.records.len() as u64 + 1;
        let previous_hash = self.records.last().map(|record| record.action_hash);
        let action_hash = action.stable_hash();
        self.records.push(AnalysisActionRecord {
            sequence,
            previous_hash,
            action_hash,
            action,
        });
        self.records.last().expect("record was just pushed")
    }

    fn execution_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        for record in &self.records {
            hasher.update_u64(record.sequence);
            hasher.update_u64(record.previous_hash.unwrap_or(0));
            hasher.update_u64(record.action_hash);
        }
        hasher.finish_u64()
    }

    fn to_json_value(&self) -> JsonValue {
        JsonValue::Array(
            self.records
                .iter()
                .map(AnalysisActionRecord::to_json_value)
                .collect::<Vec<_>>(),
        )
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let records = value
            .as_array()
            .ok_or_else(|| "analysis log must be an array".to_string())?
            .iter()
            .map(AnalysisActionRecord::from_json_value)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { records })
    }

    fn replay_state(
        &self,
        sample_id: &str,
        raw_sample: &SampleFrame,
        compensation: Option<&CompensationMatrix>,
        default_transforms: &BTreeMap<String, ChannelTransform>,
    ) -> Result<SampleAnalysisState, String> {
        let mut state = SampleAnalysisState::default();
        state.profile.transforms = default_transforms.clone();
        for record in &self.records {
            if record.action.sample_id() != sample_id {
                return Err(format!(
                    "analysis action at sequence {} belongs to sample '{}' instead of '{}'",
                    record.sequence,
                    record.action.sample_id(),
                    sample_id
                ));
            }

            match &record.action {
                AnalysisAction::SetCompensationEnabled { enabled, .. } => {
                    state.profile.compensation_enabled = *enabled;
                }
                AnalysisAction::SetCompensationOverride { matrix, .. } => {
                    state.compensation_override = Some(matrix.clone());
                }
                AnalysisAction::ClearCompensationOverride { .. } => {
                    state.compensation_override = None;
                }
                AnalysisAction::SetChannelTransform {
                    channel, transform, ..
                } => {
                    state
                        .profile
                        .transforms
                        .insert(channel.clone(), transform.clone());
                }
            }

            apply_sample_analysis(
                raw_sample,
                state.effective_compensation(compensation),
                &state.profile,
            )
            .map_err(|error| error.to_string())?;
        }

        Ok(state)
    }
}

impl ViewAction {
    fn kind(&self) -> &'static str {
        match self {
            Self::ResetPlotView { .. } => "reset_plot_view",
            Self::FocusPlotPopulation { .. } => "focus_plot_population",
            Self::ScalePlotView { .. } => "scale_plot_view",
            Self::PanPlotView { .. } => "pan_plot_view",
            Self::SetPlotViewRange { .. } => "set_plot_view_range",
        }
    }

    fn sample_id(&self) -> &str {
        match self {
            Self::ResetPlotView { sample_id, .. }
            | Self::FocusPlotPopulation { sample_id, .. }
            | Self::ScalePlotView { sample_id, .. }
            | Self::PanPlotView { sample_id, .. }
            | Self::SetPlotViewRange { sample_id, .. } => sample_id,
        }
    }

    fn plot_id(&self) -> &str {
        match self {
            Self::ResetPlotView { plot_id, .. }
            | Self::FocusPlotPopulation { plot_id, .. }
            | Self::ScalePlotView { plot_id, .. }
            | Self::PanPlotView { plot_id, .. }
            | Self::SetPlotViewRange { plot_id, .. } => plot_id,
        }
    }

    fn stable_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        hasher.update_str(&self.to_json_value().stringify_canonical());
        hasher.finish_u64()
    }

    fn to_json_value(&self) -> JsonValue {
        match self {
            Self::ResetPlotView { sample_id, plot_id } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("plot_id", JsonValue::String(plot_id.clone())),
            ]),
            Self::FocusPlotPopulation {
                sample_id,
                plot_id,
                population_id,
                padding_fraction,
            } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("plot_id", JsonValue::String(plot_id.clone())),
                ("population_id", JsonValue::String(population_id.clone())),
                ("padding_fraction", JsonValue::Number(*padding_fraction)),
            ]),
            Self::ScalePlotView {
                sample_id,
                plot_id,
                factor,
            } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("plot_id", JsonValue::String(plot_id.clone())),
                ("factor", JsonValue::Number(*factor)),
            ]),
            Self::PanPlotView {
                sample_id,
                plot_id,
                x_delta,
                y_delta,
            } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("plot_id", JsonValue::String(plot_id.clone())),
                ("x_delta", JsonValue::Number(*x_delta)),
                ("y_delta", JsonValue::Number(*y_delta)),
            ]),
            Self::SetPlotViewRange {
                sample_id,
                plot_id,
                x_min,
                x_max,
                y_min,
                y_max,
            } => JsonValue::object([
                ("kind", JsonValue::String(self.kind().to_string())),
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("plot_id", JsonValue::String(plot_id.clone())),
                ("x_min", JsonValue::Number(*x_min)),
                ("x_max", JsonValue::Number(*x_max)),
                ("y_min", JsonValue::Number(*y_min)),
                ("y_max", JsonValue::Number(*y_max)),
            ]),
        }
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let kind = required_json_string(value, "kind")?;
        match kind {
            "reset_plot_view" => Ok(Self::ResetPlotView {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
                plot_id: required_json_string(value, "plot_id")?.to_string(),
            }),
            "focus_plot_population" => Ok(Self::FocusPlotPopulation {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
                plot_id: required_json_string(value, "plot_id")?.to_string(),
                population_id: required_json_string(value, "population_id")?.to_string(),
                padding_fraction: value
                    .get("padding_fraction")
                    .and_then(JsonValue::as_f64)
                    .unwrap_or(0.08),
            }),
            "scale_plot_view" => Ok(Self::ScalePlotView {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
                plot_id: required_json_string(value, "plot_id")?.to_string(),
                factor: value
                    .get("factor")
                    .and_then(JsonValue::as_f64)
                    .ok_or_else(|| "missing field 'factor'".to_string())?,
            }),
            "pan_plot_view" => Ok(Self::PanPlotView {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
                plot_id: required_json_string(value, "plot_id")?.to_string(),
                x_delta: value
                    .get("x_delta")
                    .and_then(JsonValue::as_f64)
                    .ok_or_else(|| "missing field 'x_delta'".to_string())?,
                y_delta: value
                    .get("y_delta")
                    .and_then(JsonValue::as_f64)
                    .unwrap_or(0.0),
            }),
            "set_plot_view_range" => Ok(Self::SetPlotViewRange {
                sample_id: required_json_string(value, "sample_id")?.to_string(),
                plot_id: required_json_string(value, "plot_id")?.to_string(),
                x_min: required_json_number(value, "x_min")?,
                x_max: required_json_number(value, "x_max")?,
                y_min: required_json_number(value, "y_min")?,
                y_max: required_json_number(value, "y_max")?,
            }),
            other => Err(format!("unknown view action kind '{other}'")),
        }
    }
}

impl ViewActionLog {
    fn new() -> Self {
        Self::default()
    }

    fn records(&self) -> &[ViewActionRecord] {
        &self.records
    }

    fn append(&mut self, action: ViewAction) -> &ViewActionRecord {
        let sequence = self.records.len() as u64 + 1;
        let previous_hash = self.records.last().map(|record| record.action_hash);
        let action_hash = action.stable_hash();
        self.records.push(ViewActionRecord {
            sequence,
            previous_hash,
            action_hash,
            action,
        });
        self.records.last().expect("record was just pushed")
    }

    fn execution_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        for record in &self.records {
            hasher.update_u64(record.sequence);
            hasher.update_u64(record.previous_hash.unwrap_or(0));
            hasher.update_u64(record.action_hash);
        }
        hasher.finish_u64()
    }

    fn to_json_value(&self) -> JsonValue {
        JsonValue::Array(
            self.records
                .iter()
                .map(ViewActionRecord::to_json_value)
                .collect::<Vec<_>>(),
        )
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let records = value
            .as_array()
            .ok_or_else(|| "view log must be an array".to_string())?
            .iter()
            .map(ViewActionRecord::from_json_value)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { records })
    }

    fn replay_ranges(
        &self,
        sample_id: &str,
        sample: &SampleFrame,
        state: &WorkspaceState,
        plots: &[PlotSpec],
    ) -> Result<BTreeMap<String, PlotRangeState>, String> {
        let mut ranges = BTreeMap::new();
        for plot in plots {
            ranges.insert(plot.id.clone(), auto_plot_range(sample, plot)?);
        }

        for record in &self.records {
            if record.action.sample_id() != sample_id {
                return Err(format!(
                    "view action at sequence {} belongs to sample '{}' instead of '{}'",
                    record.sequence,
                    record.action.sample_id(),
                    sample_id
                ));
            }

            let plot = plots
                .iter()
                .find(|candidate| candidate.id == record.action.plot_id())
                .ok_or_else(|| {
                    format!(
                        "view action at sequence {} references unknown plot '{}'",
                        record.sequence,
                        record.action.plot_id()
                    )
                })?;

            let next_range = match &record.action {
                ViewAction::ResetPlotView { .. } => auto_plot_range(sample, plot)?,
                ViewAction::FocusPlotPopulation {
                    population_id,
                    padding_fraction,
                    ..
                } => focus_plot_range(sample, state, plot, population_id, *padding_fraction)?,
                ViewAction::ScalePlotView { factor, .. } => {
                    let current =
                        ranges
                            .get(record.action.plot_id())
                            .cloned()
                            .ok_or_else(|| {
                                format!(
                                    "missing active range for plot '{}'",
                                    record.action.plot_id()
                                )
                            })?;
                    scale_plot_range(&current, *factor)?
                }
                ViewAction::PanPlotView {
                    x_delta, y_delta, ..
                } => {
                    let current =
                        ranges
                            .get(record.action.plot_id())
                            .cloned()
                            .ok_or_else(|| {
                                format!(
                                    "missing active range for plot '{}'",
                                    record.action.plot_id()
                                )
                            })?;
                    pan_plot_range(&current, *x_delta, *y_delta)?
                }
                ViewAction::SetPlotViewRange {
                    x_min,
                    x_max,
                    y_min,
                    y_max,
                    ..
                } => set_plot_range(*x_min, *x_max, *y_min, *y_max)?,
            };
            ranges.insert(record.action.plot_id().to_string(), next_range);
        }

        Ok(ranges)
    }
}

impl AnalysisActionRecord {
    fn to_json_value(&self) -> JsonValue {
        JsonValue::object([
            ("sequence", JsonValue::Number(self.sequence as f64)),
            (
                "previous_hash",
                match self.previous_hash {
                    Some(value) => JsonValue::String(format!("{value:016x}")),
                    None => JsonValue::Null,
                },
            ),
            (
                "action_hash",
                JsonValue::String(format!("{:016x}", self.action_hash)),
            ),
            ("action", self.action.to_json_value()),
        ])
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let sequence = value
            .get("sequence")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| "missing field 'sequence'".to_string())?;
        let previous_hash = match value.get("previous_hash") {
            Some(JsonValue::Null) | None => None,
            Some(JsonValue::String(hex)) => Some(parse_hex_u64(hex, "previous_hash")?),
            _ => return Err("invalid field 'previous_hash'".to_string()),
        };
        let action_hash = value
            .get("action_hash")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "missing field 'action_hash'".to_string())
            .and_then(|value| parse_hex_u64(value, "action_hash"))?;
        let action = AnalysisAction::from_json_value(
            value
                .get("action")
                .ok_or_else(|| "missing field 'action'".to_string())?,
        )?;
        let expected_hash = action.stable_hash();
        if expected_hash != action_hash {
            return Err(format!(
                "analysis action hash mismatch at sequence {}: expected {:016x}, found {:016x}",
                sequence, expected_hash, action_hash
            ));
        }
        Ok(Self {
            sequence,
            previous_hash,
            action_hash,
            action,
        })
    }
}

impl ViewActionRecord {
    fn to_json_value(&self) -> JsonValue {
        JsonValue::object([
            ("sequence", JsonValue::Number(self.sequence as f64)),
            (
                "previous_hash",
                match self.previous_hash {
                    Some(value) => JsonValue::String(format!("{value:016x}")),
                    None => JsonValue::Null,
                },
            ),
            (
                "action_hash",
                JsonValue::String(format!("{:016x}", self.action_hash)),
            ),
            ("action", self.action.to_json_value()),
        ])
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let sequence = value
            .get("sequence")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| "missing field 'sequence'".to_string())?;
        let previous_hash = match value.get("previous_hash") {
            Some(JsonValue::Null) | None => None,
            Some(JsonValue::String(hex)) => Some(parse_hex_u64(hex, "previous_hash")?),
            _ => return Err("invalid field 'previous_hash'".to_string()),
        };
        let action_hash = value
            .get("action_hash")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "missing field 'action_hash'".to_string())
            .and_then(|value| parse_hex_u64(value, "action_hash"))?;
        let action = ViewAction::from_json_value(
            value
                .get("action")
                .ok_or_else(|| "missing field 'action'".to_string())?,
        )?;
        let expected_hash = action.stable_hash();
        if expected_hash != action_hash {
            return Err(format!(
                "view action hash mismatch at sequence {}: expected {:016x}, found {:016x}",
                sequence, expected_hash, action_hash
            ));
        }
        Ok(Self {
            sequence,
            previous_hash,
            action_hash,
            action,
        })
    }
}

struct WorkspaceSampleSpec {
    id: String,
    display_name: String,
    group_label: String,
    metadata: SampleMetadata,
    source: WorkspaceSampleSource,
    source_data_set_index: usize,
    integrity: Option<WorkspaceSampleIntegrity>,
}

enum WorkspaceSampleSource {
    EmbeddedDemo,
    FcsFile(String),
}

#[derive(Clone, Debug)]
struct WorkspaceSampleIntegrity {
    sample_fingerprint: u64,
    compensation_hash: u64,
    acquisition_hash: Option<u64>,
    source_byte_count: Option<u64>,
    source_stable_hash: Option<u64>,
}

#[derive(Clone, Debug)]
struct SourceByteIntegrity {
    byte_count: u64,
    stable_hash: u64,
}

struct WorkspaceDocument {
    active_sample_id: String,
    sample_specs: Vec<WorkspaceSampleSpec>,
    derived_metric: DerivedMetricDefinition,
    command_logs: BTreeMap<String, CommandLog>,
    analysis_logs: BTreeMap<String, AnalysisActionLog>,
    view_logs: BTreeMap<String, ViewActionLog>,
    redo_stacks: BTreeMap<String, Vec<Command>>,
}

pub struct DesktopSession {
    environment: ReplayEnvironment,
    sample_artifacts: BTreeMap<String, DesktopSampleArtifact>,
    sample_id: String,
    sample_order: Vec<String>,
    sample_info: BTreeMap<String, DesktopSampleInfo>,
    derived_metric: DerivedMetricDefinition,
    command_logs: BTreeMap<String, CommandLog>,
    analysis_logs: BTreeMap<String, AnalysisActionLog>,
    view_logs: BTreeMap<String, ViewActionLog>,
    redo_stacks: BTreeMap<String, Vec<Command>>,
    comparison_cache: BTreeMap<String, PopulationComparisonSnapshot>,
}

impl DesktopSession {
    fn new() -> Result<Self, String> {
        let sample_id = "desktop-demo".to_string();
        let sample = demo_sample(sample_id.clone())?;

        let mut environment = ReplayEnvironment::new();
        environment
            .insert_sample(sample.clone())
            .map_err(|error| error.to_string())?;
        let mut sample_artifacts = BTreeMap::new();
        sample_artifacts.insert(
            sample_id.clone(),
            DesktopSampleArtifact {
                raw_sample: sample,
                compensation: None,
                acquisition: FcsAcquisitionMetadata::default(),
                default_transforms: BTreeMap::new(),
            },
        );

        let mut sample_info = BTreeMap::new();
        sample_info.insert(
            sample_id.clone(),
            DesktopSampleInfo {
                display_name: "Demo Sample".to_string(),
                source_path: None,
                source_data_set_index: 0,
                group_label: default_group_label(),
                metadata: SampleMetadata::default(),
            },
        );
        let mut command_logs = BTreeMap::new();
        command_logs.insert(sample_id.clone(), CommandLog::new());
        let mut analysis_logs = BTreeMap::new();
        analysis_logs.insert(sample_id.clone(), AnalysisActionLog::new());
        let mut view_logs = BTreeMap::new();
        view_logs.insert(sample_id.clone(), ViewActionLog::new());
        let mut redo_stacks = BTreeMap::new();
        redo_stacks.insert(sample_id.clone(), Vec::new());
        let derived_metric = default_derived_metric_for_sample(
            sample_artifacts
                .get(&sample_id)
                .map(|artifact| &artifact.raw_sample),
        );

        Ok(Self {
            environment,
            sample_artifacts,
            sample_id,
            sample_order: vec!["desktop-demo".to_string()],
            sample_info,
            derived_metric,
            command_logs,
            analysis_logs,
            view_logs,
            redo_stacks,
            comparison_cache: BTreeMap::new(),
        })
    }

    fn reset(&mut self) -> JsonValue {
        for log in self.command_logs.values_mut() {
            *log = CommandLog::new();
        }
        for log in self.analysis_logs.values_mut() {
            *log = AnalysisActionLog::new();
        }
        for log in self.view_logs.values_mut() {
            *log = ViewActionLog::new();
        }
        for redo_stack in self.redo_stacks.values_mut() {
            redo_stack.clear();
        }
        self.clear_comparison_cache();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn clear_comparison_cache(&mut self) {
        self.comparison_cache.clear();
    }

    fn snapshot_value(&self) -> Result<JsonValue, String> {
        let artifact = self.active_sample_artifact()?;
        let sample = &artifact.raw_sample;
        let sample_info = self
            .sample_info
            .get(&self.sample_id)
            .ok_or_else(|| format!("missing sample info '{}'", self.sample_id))?;
        let command_log = self
            .command_logs
            .get(&self.sample_id)
            .ok_or_else(|| format!("missing command log for sample '{}'", self.sample_id))?;
        let analysis_log = self
            .analysis_logs
            .get(&self.sample_id)
            .ok_or_else(|| format!("missing analysis log for sample '{}'", self.sample_id))?;
        let view_log = self
            .view_logs
            .get(&self.sample_id)
            .ok_or_else(|| format!("missing view log for sample '{}'", self.sample_id))?;
        let redo_stack = self
            .redo_stacks
            .get(&self.sample_id)
            .ok_or_else(|| format!("missing redo state for sample '{}'", self.sample_id))?;
        let SampleReplay {
            compensated: compensated_sample,
            display: processed_sample,
            analysis_state,
            state,
            execution_hash,
        } = self.active_replay_frames()?;
        let plot_specs = default_plot_specs(&processed_sample);
        let plot_ranges = view_log.replay_ranges(
            processed_sample.sample_id(),
            &processed_sample,
            &state,
            &plot_specs,
        )?;
        let mut session_hasher = StableHasher::new();
        session_hasher.update_u64(execution_hash);
        session_hasher.update_u64(view_log.execution_hash());
        let execution_hash = session_hasher.finish_u64();

        Ok(JsonValue::object([
            ("status", JsonValue::String("ready".to_string())),
            ("application", desktop_application_json()),
            ("ground_rules", ground_rules_json()),
            (
                "stack",
                JsonValue::object([
                    ("engine", JsonValue::String("Rust".to_string())),
                    ("desktop", JsonValue::String("Qt/QML".to_string())),
                    ("backend", JsonValue::String("Rust".to_string())),
                ]),
            ),
            (
                "samples",
                samples_json(&self.environment, &self.sample_order, &self.sample_info),
            ),
            (
                "assay_workflow_readiness",
                assay_workflow_readiness_json(
                    &self.sample_order,
                    &self.sample_info,
                    &self.sample_artifacts,
                ),
            ),
            (
                "gate_template_readiness",
                self.gate_template_readiness_json()?,
            ),
            (
                "sample",
                sample_json(
                    sample,
                    sample_info,
                    &artifact.acquisition,
                    analysis_state.effective_compensation(artifact.compensation.as_ref()),
                    &analysis_state.profile,
                    analysis_state.compensation_override_active(),
                ),
            ),
            (
                "command_count",
                JsonValue::Number(command_log.records().len() as f64),
            ),
            (
                "analysis_action_count",
                JsonValue::Number(analysis_log.len() as f64),
            ),
            (
                "view_action_count",
                JsonValue::Number(view_log.records().len() as f64),
            ),
            ("can_undo", JsonValue::Bool(!command_log.is_empty())),
            ("can_redo", JsonValue::Bool(!redo_stack.is_empty())),
            (
                "command_log_hash",
                JsonValue::String(format!("{:016x}", command_log.execution_hash())),
            ),
            (
                "execution_hash",
                JsonValue::String(format!("{:016x}", execution_hash)),
            ),
            (
                "comparison_state_hash",
                JsonValue::String(format!("{:016x}", self.comparison_state_hash()?)),
            ),
            ("commands", commands_json(command_log)),
            ("analysis_actions", analysis_actions_json(analysis_log)),
            (
                "populations",
                populations_json(sample, &state, command_log)?,
            ),
            (
                "population_stats",
                population_stats_json(&compensated_sample, &state)?,
            ),
            ("derived_metric", self.derived_metric.to_json_value()),
            (
                "plots",
                plots_json(
                    &processed_sample,
                    &state,
                    command_log,
                    &analysis_state.profile,
                    &plot_specs,
                    &plot_ranges,
                )?,
            ),
            (
                "phase0_focus",
                JsonValue::Array(
                    [
                        "FCS ingestion robustness",
                        "Deterministic gating kernel",
                        "Replayable command log",
                        "Local and service parity",
                    ]
                    .into_iter()
                    .map(|value| JsonValue::String(value.to_string()))
                    .collect(),
                ),
            ),
            (
                "desktop_surface",
                JsonValue::Array(
                    [
                        "Stateful command dispatch from QML",
                        "Shared-engine replay on every action",
                        "Drag-authored gates become explicit commands",
                        "Undo and redo stay in the command log",
                    ]
                    .into_iter()
                    .map(|value| JsonValue::String(value.to_string()))
                    .collect(),
                ),
            ),
        ]))
    }

    fn dispatch_json(&mut self, command_json: &str) -> JsonValue {
        let value = match JsonValue::parse(command_json) {
            Ok(value) => value,
            Err(error) => return error_json_value(error.to_string()),
        };

        match value.get("kind").and_then(JsonValue::as_str) {
            Some("set_compensation_enabled")
            | Some("set_compensation_override")
            | Some("clear_compensation_override")
            | Some("set_channel_transform") => {
                return self.dispatch_analysis_json(&value);
            }
            Some("reset_plot_view")
            | Some("focus_plot_population")
            | Some("scale_plot_view")
            | Some("pan_plot_view")
            | Some("set_plot_view_range") => {
                return self.dispatch_view_json(&value);
            }
            Some("quadrant_gate") => {
                return self.dispatch_quadrant_json(&value);
            }
            _ => {}
        }

        let command = match Command::from_json_value(&value) {
            Ok(command) => command,
            Err(error) => return error_json_value(error.to_string()),
        };

        if command.sample_id() != self.sample_id {
            return error_json_value(format!(
                "command sample '{}' does not match desktop sample '{}'",
                command.sample_id(),
                self.sample_id
            ));
        }

        let mut next_log = match self.active_command_log() {
            Ok(log) => log.clone(),
            Err(message) => return error_json_value(message),
        };
        // Bind the gate to the transforms it was drawn in, so later display
        // transform changes cannot silently change which events it selects.
        let profile = match self.active_analysis_profile() {
            Ok(profile) => profile,
            Err(message) => return error_json_value(message),
        };
        let command = match next_log
            .bind_command_transforms(command, |channel| profile.transform_for(channel))
        {
            Ok(command) => command,
            Err(error) => return error_json_value(error.to_string()),
        };
        next_log.append(command);
        let (_, _, _, replay_environment) = match self.active_processed_environment() {
            Ok(state) => state,
            Err(message) => return error_json_value(message),
        };
        if let Err(error) = next_log.replay(&replay_environment) {
            return error_json_value(error.to_string());
        }

        if let Some(log) = self.command_logs.get_mut(&self.sample_id) {
            *log = next_log;
        }
        if let Some(redo_stack) = self.redo_stacks.get_mut(&self.sample_id) {
            redo_stack.clear();
        }
        self.clear_comparison_cache();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn dispatch_quadrant_json(&mut self, value: &JsonValue) -> JsonValue {
        let commands = match self.quadrant_commands_from_json(value) {
            Ok(commands) => commands,
            Err(message) => return error_json_value(message),
        };

        let mut next_log = match self.active_command_log() {
            Ok(log) => log.clone(),
            Err(message) => return error_json_value(message),
        };
        let profile = match self.active_analysis_profile() {
            Ok(profile) => profile,
            Err(message) => return error_json_value(message),
        };
        for command in commands {
            let command = match next_log
                .bind_command_transforms(command, |channel| profile.transform_for(channel))
            {
                Ok(command) => command,
                Err(error) => return error_json_value(error.to_string()),
            };
            next_log.append(command);
        }
        let (_, _, _, replay_environment) = match self.active_processed_environment() {
            Ok(state) => state,
            Err(message) => return error_json_value(message),
        };
        if let Err(error) = next_log.replay(&replay_environment) {
            return error_json_value(error.to_string());
        }

        if let Some(log) = self.command_logs.get_mut(&self.sample_id) {
            *log = next_log;
        }
        if let Some(redo_stack) = self.redo_stacks.get_mut(&self.sample_id) {
            redo_stack.clear();
        }
        self.clear_comparison_cache();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn quadrant_commands_from_json(&self, value: &JsonValue) -> Result<Vec<Command>, String> {
        let sample_id = required_json_string(value, "sample_id")?.to_string();
        if sample_id != self.sample_id {
            return Err(format!(
                "quadrant gate sample '{}' does not match desktop sample '{}'",
                sample_id, self.sample_id
            ));
        }
        let base_population_id = required_json_string(value, "base_population_id")?
            .trim()
            .to_string();
        if base_population_id.is_empty() {
            return Err("quadrant gate base_population_id cannot be empty".to_string());
        }
        let parent_population = value
            .get("parent_population")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let x_channel = required_json_string(value, "x_channel")?.to_string();
        let y_channel = required_json_string(value, "y_channel")?.to_string();
        let x_min = required_json_number(value, "x_min")?;
        let x_threshold = required_json_number(value, "x_threshold")?;
        let x_max = required_json_number(value, "x_max")?;
        let y_min = required_json_number(value, "y_min")?;
        let y_threshold = required_json_number(value, "y_threshold")?;
        let y_max = required_json_number(value, "y_max")?;

        if !(x_min < x_threshold && x_threshold < x_max) {
            return Err("quadrant x_threshold must be between x_min and x_max".to_string());
        }
        if !(y_min < y_threshold && y_threshold < y_max) {
            return Err("quadrant y_threshold must be between y_min and y_max".to_string());
        }

        let quadrants = [
            ("x_low_y_low", x_min, x_threshold, y_min, y_threshold),
            ("x_high_y_low", x_threshold, x_max, y_min, y_threshold),
            ("x_high_y_high", x_threshold, x_max, y_threshold, y_max),
            ("x_low_y_high", x_min, x_threshold, y_threshold, y_max),
        ];

        Ok(quadrants
            .into_iter()
            .map(
                |(suffix, x_min, x_max, y_min, y_max)| Command::RectangleGate {
                    sample_id: sample_id.clone(),
                    population_id: format!("{base_population_id}_{suffix}"),
                    parent_population: parent_population.clone(),
                    x_channel: x_channel.clone(),
                    y_channel: y_channel.clone(),
                    x_min,
                    x_max,
                    y_min,
                    y_max,
                    x_transform: None,
                    y_transform: None,
                },
            )
            .collect())
    }

    fn dispatch_analysis_json(&mut self, value: &JsonValue) -> JsonValue {
        let action = match AnalysisAction::from_json_value(value) {
            Ok(action) => action,
            Err(message) => return error_json_value(message),
        };

        if action.sample_id() != self.sample_id {
            return error_json_value(format!(
                "analysis action sample '{}' does not match desktop sample '{}'",
                action.sample_id(),
                self.sample_id
            ));
        }

        let mut next_log = match self.active_analysis_log() {
            Ok(log) => log.clone(),
            Err(message) => return error_json_value(message),
        };
        next_log.append(action);

        let artifact = match self.active_sample_artifact() {
            Ok(artifact) => artifact,
            Err(message) => return error_json_value(message),
        };
        let analysis_state = match next_log.replay_state(
            artifact.raw_sample.sample_id(),
            &artifact.raw_sample,
            artifact.compensation.as_ref(),
            &artifact.default_transforms,
        ) {
            Ok(state) => state,
            Err(message) => return error_json_value(message),
        };
        let replay_environment = match analysis_frames(
            &artifact.raw_sample,
            analysis_state.effective_compensation(artifact.compensation.as_ref()),
            &analysis_state.profile,
        )
        .and_then(|(compensated, _)| gating_environment(&compensated, &analysis_state.profile))
        {
            Ok(environment) => environment,
            Err(message) => return error_json_value(message),
        };
        if let Err(error) = self.active_command_log().and_then(|command_log| {
            command_log
                .replay(&replay_environment)
                .map_err(|error| error.to_string())
        }) {
            return error_json_value(error);
        }

        if let Some(log) = self.analysis_logs.get_mut(&self.sample_id) {
            *log = next_log;
        }
        self.clear_comparison_cache();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn dispatch_view_json(&mut self, value: &JsonValue) -> JsonValue {
        let action = match ViewAction::from_json_value(value) {
            Ok(action) => action,
            Err(message) => return error_json_value(message),
        };

        if action.sample_id() != self.sample_id {
            return error_json_value(format!(
                "view action sample '{}' does not match desktop sample '{}'",
                action.sample_id(),
                self.sample_id
            ));
        }

        let mut next_log = match self.active_view_log() {
            Ok(log) => log.clone(),
            Err(message) => return error_json_value(message),
        };
        next_log.append(action);

        let SampleReplay {
            display: processed_sample,
            state,
            ..
        } = match self.active_replay_frames() {
            Ok(replay) => replay,
            Err(message) => return error_json_value(message),
        };
        let plot_specs = default_plot_specs(&processed_sample);
        if let Err(message) = next_log.replay_ranges(
            processed_sample.sample_id(),
            &processed_sample,
            &state,
            &plot_specs,
        ) {
            return error_json_value(message);
        }

        if let Some(log) = self.view_logs.get_mut(&self.sample_id) {
            *log = next_log;
        }
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn undo(&mut self) -> JsonValue {
        let sample_id = self.sample_id.clone();
        let popped = match self.command_logs.get_mut(&sample_id) {
            Some(command_log) => command_log.pop(),
            None => {
                return error_json_value(format!("missing command log for sample '{sample_id}'"));
            }
        };

        match popped {
            Some(record) => {
                if let Some(redo_stack) = self.redo_stacks.get_mut(&sample_id) {
                    redo_stack.push(record.command);
                }
                self.clear_comparison_cache();
                self.snapshot_value()
                    .unwrap_or_else(|message| error_json_value(message))
            }
            None => error_json_value("there is no command to undo"),
        }
    }

    fn redo(&mut self) -> JsonValue {
        let sample_id = self.sample_id.clone();
        let next_command = match self.redo_stacks.get_mut(&sample_id) {
            Some(redo_stack) => redo_stack.pop(),
            None => {
                return error_json_value(format!("missing redo state for sample '{sample_id}'"));
            }
        };

        match next_command {
            Some(command) => {
                let mut next_log = match self.active_command_log() {
                    Ok(log) => log.clone(),
                    Err(message) => return error_json_value(message),
                };
                next_log.append(command);
                let (_, _, _, replay_environment) = match self.active_processed_environment() {
                    Ok(state) => state,
                    Err(message) => return error_json_value(message),
                };
                if let Err(error) = next_log.replay(&replay_environment) {
                    return error_json_value(error.to_string());
                }
                if let Some(log) = self.command_logs.get_mut(&sample_id) {
                    *log = next_log;
                }
                self.clear_comparison_cache();
                self.snapshot_value()
                    .unwrap_or_else(|message| error_json_value(message))
            }
            None => error_json_value("there is no command to redo"),
        }
    }

    fn import_fcs_json(&mut self, file_paths_json: &str) -> JsonValue {
        let paths = match parse_import_paths(file_paths_json) {
            Ok(paths) => paths,
            Err(message) => return error_json_value(message),
        };

        let imported = match ImportedSession::from_paths(&paths) {
            Ok(imported) => imported,
            Err(message) => return error_json_value(message),
        };

        self.environment = imported.environment;
        self.sample_artifacts = imported.sample_artifacts;
        self.sample_id = imported.active_sample_id;
        self.sample_order = imported.sample_order;
        self.sample_info = imported.sample_info;
        self.derived_metric = imported.derived_metric;
        self.command_logs = imported.command_logs;
        self.analysis_logs = imported.analysis_logs;
        self.view_logs = imported.view_logs;
        self.redo_stacks = imported.redo_stacks;
        self.clear_comparison_cache();

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn select_sample(&mut self, sample_id: &str) -> JsonValue {
        if !self.sample_info.contains_key(sample_id) {
            return error_json_value(format!("unknown sample '{sample_id}'"));
        }

        self.sample_id = sample_id.to_string();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn save_workspace(&self, workspace_path: &str) -> JsonValue {
        if workspace_path.trim().is_empty() {
            return error_json_value("workspace path cannot be empty");
        }

        let document = match self.workspace_document_json() {
            Ok(value) => value.stringify_canonical(),
            Err(message) => return error_json_value(message),
        };

        if let Err(error) = fs::write(workspace_path, document) {
            return error_json_value(format!(
                "failed to write workspace '{}': {error}",
                workspace_path
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn save_workspace_bundle(&self, bundle_path: &str) -> JsonValue {
        let bundle_path = bundle_path.trim();
        if bundle_path.is_empty() {
            return error_json_value("workspace bundle path cannot be empty");
        }

        let bundle_dir = Path::new(bundle_path);
        if bundle_dir.exists() && !bundle_dir.is_dir() {
            return error_json_value(format!(
                "workspace bundle path '{}' exists but is not a directory",
                bundle_path
            ));
        }

        let samples_dir = bundle_dir.join("samples");
        if let Err(error) = fs::create_dir_all(&samples_dir) {
            return error_json_value(format!(
                "failed to create workspace bundle '{}': {error}",
                bundle_path
            ));
        }

        let mut source_overrides = BTreeMap::new();
        let mut source_byte_integrity = BTreeMap::new();
        let mut bundled_sources: BTreeMap<String, (String, SourceByteIntegrity)> = BTreeMap::new();
        for sample_id in &self.sample_order {
            let Some(info) = self.sample_info.get(sample_id) else {
                return error_json_value(format!("missing sample info for '{sample_id}'"));
            };
            let Some(source_path) = &info.source_path else {
                continue;
            };

            let source = Path::new(source_path);
            let source_key = portable_bundle_source_key(source);
            let (relative_source, byte_integrity) =
                if let Some(existing) = bundled_sources.get(&source_key) {
                    existing.clone()
                } else {
                    let source_index = bundled_sources.len();
                    let file_name = portable_bundle_source_file_name(source_index, source);
                    let relative_path = Path::new("samples").join(file_name);
                    let destination = bundle_dir.join(&relative_path);
                    let bytes = match fs::read(source) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            return error_json_value(format!(
                                "failed to read sample '{}' for workspace bundle: {error}",
                                source_path
                            ));
                        }
                    };
                    let byte_integrity = source_byte_integrity_for_bytes(&bytes);
                    if let Err(error) = fs::write(&destination, &bytes) {
                        return error_json_value(format!(
                            "failed to copy sample '{}' into workspace bundle: {error}",
                            source_path
                        ));
                    }
                    let bundled = (relative_path.to_string_lossy().to_string(), byte_integrity);
                    bundled_sources.insert(source_key, bundled.clone());
                    bundled
                };

            source_overrides.insert(
                sample_id.clone(),
                WorkspaceSampleSource::FcsFile(relative_source),
            );
            source_byte_integrity.insert(sample_id.clone(), byte_integrity);
        }

        let document = match self
            .workspace_document_json_with_sources(&source_overrides, &source_byte_integrity)
        {
            Ok(value) => value.stringify_canonical(),
            Err(message) => return error_json_value(message),
        };
        let manifest_path = bundle_dir.join("workspace.parallax.json");
        if let Err(error) = fs::write(&manifest_path, document) {
            return error_json_value(format!(
                "failed to write workspace bundle manifest '{}': {error}",
                manifest_path.to_string_lossy()
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn load_workspace(&mut self, workspace_path: &str) -> JsonValue {
        if workspace_path.trim().is_empty() {
            return error_json_value("workspace path cannot be empty");
        }

        let document = match fs::read_to_string(workspace_path) {
            Ok(document) => document,
            Err(error) => {
                return error_json_value(format!(
                    "failed to read workspace '{}': {error}",
                    workspace_path
                ));
            }
        };

        let workspace = match WorkspaceDocument::from_json_str(&document) {
            Ok(workspace) => workspace,
            Err(message) => return error_json_value(message),
        };

        let imported = match ImportedSession::from_workspace_document(workspace) {
            Ok(imported) => imported,
            Err(message) => return error_json_value(message),
        };

        self.environment = imported.environment;
        self.sample_artifacts = imported.sample_artifacts;
        self.sample_id = imported.active_sample_id;
        self.sample_order = imported.sample_order;
        self.sample_info = imported.sample_info;
        self.derived_metric = imported.derived_metric;
        self.command_logs = imported.command_logs;
        self.analysis_logs = imported.analysis_logs;
        self.view_logs = imported.view_logs;
        self.redo_stacks = imported.redo_stacks;
        self.clear_comparison_cache();

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn load_workspace_bundle(&mut self, bundle_path: &str) -> JsonValue {
        let bundle_path = bundle_path.trim();
        if bundle_path.is_empty() {
            return error_json_value("workspace bundle path cannot be empty");
        }

        let bundle_dir = Path::new(bundle_path);
        let manifest_path = bundle_dir.join("workspace.parallax.json");
        let document = match fs::read_to_string(&manifest_path) {
            Ok(document) => document,
            Err(error) => {
                return error_json_value(format!(
                    "failed to read workspace bundle manifest '{}': {error}",
                    manifest_path.to_string_lossy()
                ));
            }
        };

        let mut workspace = match WorkspaceDocument::from_json_str(&document) {
            Ok(workspace) => workspace,
            Err(message) => return error_json_value(message),
        };
        workspace.resolve_relative_sources(bundle_dir);

        let imported = match ImportedSession::from_workspace_document(workspace) {
            Ok(imported) => imported,
            Err(message) => return error_json_value(message),
        };

        self.environment = imported.environment;
        self.sample_artifacts = imported.sample_artifacts;
        self.sample_id = imported.active_sample_id;
        self.sample_order = imported.sample_order;
        self.sample_info = imported.sample_info;
        self.derived_metric = imported.derived_metric;
        self.command_logs = imported.command_logs;
        self.analysis_logs = imported.analysis_logs;
        self.view_logs = imported.view_logs;
        self.redo_stacks = imported.redo_stacks;
        self.clear_comparison_cache();

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn export_population_stats_csv(&self, export_path: &str) -> JsonValue {
        if export_path.trim().is_empty() {
            return error_json_value("stats export path cannot be empty");
        }

        let (processed_sample, _, state, _) = match self.active_replay_state() {
            Ok(values) => values,
            Err(message) => return error_json_value(message),
        };
        let stats = match compute_population_stats_table(&processed_sample, &state) {
            Ok(stats) => stats,
            Err(error) => return error_json_value(error.to_string()),
        };
        let csv = population_stats_csv(&stats, &self.sample_info);

        if let Err(error) = fs::write(export_path, csv) {
            return error_json_value(format!(
                "failed to write stats export '{}': {error}",
                export_path
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn apply_active_template_to_other_samples(&mut self) -> JsonValue {
        if self.sample_order.len() < 2 {
            return error_json_value("template application requires at least two loaded samples");
        }

        let source_sample_id = self.sample_id.clone();
        let source_log = match self.command_log_for_sample(&source_sample_id) {
            Ok(log) => log,
            Err(message) => return error_json_value(message),
        };
        if source_log.is_empty() {
            return error_json_value("active sample has no gate commands to apply as a template");
        }

        let mut candidate_logs = Vec::new();
        for target_sample_id in self
            .sample_order
            .iter()
            .filter(|sample_id| sample_id.as_str() != source_sample_id)
        {
            let next_log = match self.template_log_for_target(&source_sample_id, target_sample_id) {
                Ok(log) => log,
                Err(message) => return error_json_value(message),
            };
            let (_, _, _, replay_environment) =
                match self.processed_environment_for_sample(target_sample_id) {
                    Ok(values) => values,
                    Err(message) => return error_json_value(message),
                };
            if let Err(error) = next_log.replay(&replay_environment) {
                return error_json_value(format!(
                    "template is incompatible with sample '{}': {}",
                    target_sample_id, error
                ));
            }
            candidate_logs.push((target_sample_id.clone(), next_log));
        }

        for (sample_id, next_log) in candidate_logs {
            if let Some(log) = self.command_logs.get_mut(&sample_id) {
                *log = next_log;
            }
            if let Some(redo_stack) = self.redo_stacks.get_mut(&sample_id) {
                redo_stack.clear();
            }
            if let Some(view_log) = self.view_logs.get_mut(&sample_id) {
                *view_log = ViewActionLog::new();
            }
        }
        self.clear_comparison_cache();

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn save_active_gate_template(&self, template_path: &str) -> JsonValue {
        if template_path.trim().is_empty() {
            return error_json_value("gate template path cannot be empty");
        }

        let source_sample_id = self.sample_id.clone();
        let source_info = match self.sample_info.get(&source_sample_id) {
            Some(info) => info,
            None => return error_json_value(format!("missing sample info '{}'", source_sample_id)),
        };
        let source_log = match self.command_log_for_sample(&source_sample_id) {
            Ok(log) => log,
            Err(message) => return error_json_value(message),
        };
        if source_log.is_empty() {
            return error_json_value("active sample has no gate commands to save as a template");
        }
        let source_log = match self.bound_command_log_for_sample(&source_sample_id) {
            Ok(log) => log,
            Err(message) => return error_json_value(message),
        };

        let document =
            match gate_template_document_json(&source_sample_id, source_info, &source_log) {
                Ok(value) => value.stringify_canonical(),
                Err(message) => return error_json_value(message),
            };
        if let Err(error) = fs::write(template_path, document) {
            return error_json_value(format!(
                "failed to write gate template '{}': {error}",
                template_path
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn load_gate_template(&mut self, template_path: &str) -> JsonValue {
        if template_path.trim().is_empty() {
            return error_json_value("gate template path cannot be empty");
        }

        let bytes = match fs::read_to_string(template_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                return error_json_value(format!(
                    "failed to read gate template '{}': {error}",
                    template_path
                ));
            }
        };
        let template_log = match parse_gate_template_command_log(&bytes) {
            Ok(log) => log,
            Err(message) => return error_json_value(message),
        };
        if template_log.is_empty() {
            return error_json_value("gate template does not contain any commands");
        }

        let target_sample_id = self.sample_id.clone();
        let next_log = remap_command_log_to_sample(&template_log, &target_sample_id);
        let (_, _, _, replay_environment) =
            match self.processed_environment_for_sample(&target_sample_id) {
                Ok(values) => values,
                Err(message) => return error_json_value(message),
            };
        if let Err(error) = next_log.replay(&replay_environment) {
            return error_json_value(format!(
                "gate template is incompatible with sample '{}': {}",
                target_sample_id, error
            ));
        }

        if let Some(log) = self.command_logs.get_mut(&target_sample_id) {
            *log = next_log;
        }
        if let Some(redo_stack) = self.redo_stacks.get_mut(&target_sample_id) {
            redo_stack.clear();
        }
        if let Some(view_log) = self.view_logs.get_mut(&target_sample_id) {
            *view_log = ViewActionLog::new();
        }
        self.clear_comparison_cache();

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn export_batch_population_stats_csv(&self, export_path: &str) -> JsonValue {
        if export_path.trim().is_empty() {
            return error_json_value("batch stats export path cannot be empty");
        }

        let mut stats = Vec::new();
        for sample_id in &self.sample_order {
            let (processed_sample, _, state, _) = match self.replay_state_for_sample(sample_id) {
                Ok(values) => values,
                Err(message) => return error_json_value(message),
            };
            let sample_stats = match compute_population_stats_table(&processed_sample, &state) {
                Ok(stats) => stats,
                Err(error) => return error_json_value(error.to_string()),
            };
            stats.extend(sample_stats);
        }

        let csv = population_stats_csv(&stats, &self.sample_info);
        if let Err(error) = fs::write(export_path, csv) {
            return error_json_value(format!(
                "failed to write batch stats export '{}': {error}",
                export_path
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn population_comparison(&mut self, population_key: &str) -> JsonValue {
        let snapshot = match self.population_comparison_snapshot(population_key) {
            Ok(snapshot) => snapshot,
            Err(message) => return error_json_value(message),
        };
        let active_group_label = snapshot.active_group_label.clone();
        let rows = snapshot.rows;
        let group_summaries = population_group_summaries(&rows, &active_group_label);
        let available_sample_count = rows.iter().filter(|row| row.status == "available").count();
        let missing_sample_count = rows.len().saturating_sub(available_sample_count);

        JsonValue::object([
            ("status", JsonValue::String("ready".to_string())),
            (
                "population_comparison",
                JsonValue::object([
                    ("key", JsonValue::String(snapshot.population_key)),
                    ("population_id", JsonValue::String(snapshot.population_id)),
                    (
                        "active_sample_id",
                        JsonValue::String(self.sample_id.clone()),
                    ),
                    (
                        "available_sample_count",
                        JsonValue::Number(available_sample_count as f64),
                    ),
                    (
                        "missing_sample_count",
                        JsonValue::Number(missing_sample_count as f64),
                    ),
                    ("active_group_label", JsonValue::String(active_group_label)),
                    ("derived_metric", self.derived_metric.to_json_value()),
                    (
                        "samples",
                        JsonValue::Array(
                            rows.into_iter()
                                .map(population_comparison_row_json)
                                .collect::<Vec<_>>(),
                        ),
                    ),
                    (
                        "group_summaries",
                        JsonValue::Array(
                            group_summaries
                                .into_iter()
                                .map(population_group_summary_row_json)
                                .collect::<Vec<_>>(),
                        ),
                    ),
                ]),
            ),
        ])
    }

    fn export_population_comparison_csv(
        &mut self,
        population_key: &str,
        export_path: &str,
    ) -> JsonValue {
        if export_path.trim().is_empty() {
            return error_json_value("population comparison export path cannot be empty");
        }

        let snapshot = match self.population_comparison_snapshot(population_key) {
            Ok(snapshot) => snapshot,
            Err(message) => return error_json_value(message),
        };
        let csv = population_comparison_csv(
            &snapshot.population_key,
            &snapshot.population_id,
            &self.sample_id,
            &snapshot.active_group_label,
            &snapshot.rows,
        );
        if let Err(error) = fs::write(export_path, csv) {
            return error_json_value(format!(
                "failed to write population comparison export '{}': {error}",
                export_path
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn export_population_group_summary_csv(
        &mut self,
        population_key: &str,
        export_path: &str,
    ) -> JsonValue {
        if export_path.trim().is_empty() {
            return error_json_value("population group summary export path cannot be empty");
        }

        let snapshot = match self.population_comparison_snapshot(population_key) {
            Ok(snapshot) => snapshot,
            Err(message) => return error_json_value(message),
        };
        let group_summaries =
            population_group_summaries(&snapshot.rows, &snapshot.active_group_label);
        let csv = population_group_summary_csv(
            &snapshot.population_key,
            &snapshot.population_id,
            &self.sample_id,
            &snapshot.active_group_label,
            &group_summaries,
        );
        if let Err(error) = fs::write(export_path, csv) {
            return error_json_value(format!(
                "failed to write population group summary export '{}': {error}",
                export_path
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn set_derived_metric_from_json(&mut self, metric_json: &str) -> JsonValue {
        let value = match JsonValue::parse(metric_json) {
            Ok(value) => value,
            Err(error) => return error_json_value(error.to_string()),
        };
        let metric = match DerivedMetricDefinition::from_json_value(&value) {
            Ok(metric) => metric,
            Err(message) => return error_json_value(message),
        };

        let active_sample = match self.active_sample_artifact() {
            Ok(artifact) => &artifact.raw_sample,
            Err(message) => return error_json_value(message),
        };
        if let Err(message) = validate_derived_metric_for_sample(active_sample, &metric) {
            return error_json_value(message);
        }

        self.derived_metric = metric;
        self.clear_comparison_cache();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn export_population_derived_metric_csv(
        &mut self,
        population_key: &str,
        export_path: &str,
    ) -> JsonValue {
        if export_path.trim().is_empty() {
            return error_json_value("population derived metric export path cannot be empty");
        }

        let snapshot = match self.population_comparison_snapshot(population_key) {
            Ok(snapshot) => snapshot,
            Err(message) => return error_json_value(message),
        };
        let csv = population_derived_metric_csv(
            &snapshot.population_key,
            &snapshot.population_id,
            &self.sample_id,
            &self.derived_metric,
            &snapshot.rows,
        );
        if let Err(error) = fs::write(export_path, csv) {
            return error_json_value(format!(
                "failed to write population derived metric export '{}': {error}",
                export_path
            ));
        }

        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn set_sample_group_label(&mut self, sample_id: &str, group_label: &str) -> JsonValue {
        let info = match self.sample_info.get_mut(sample_id) {
            Some(info) => info,
            None => return error_json_value(format!("unknown sample '{sample_id}'")),
        };
        info.group_label = normalize_group_label(group_label);
        self.clear_comparison_cache();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn set_sample_metadata_from_json(&mut self, sample_id: &str, metadata_json: &str) -> JsonValue {
        let value = match JsonValue::parse(metadata_json) {
            Ok(value) => value,
            Err(error) => return error_json_value(error.to_string()),
        };
        let metadata = match SampleMetadata::from_json_value(&value) {
            Ok(metadata) => metadata,
            Err(message) => return error_json_value(message),
        };
        let info = match self.sample_info.get_mut(sample_id) {
            Some(info) => info,
            None => return error_json_value(format!("unknown sample '{sample_id}'")),
        };
        info.metadata = metadata;
        self.clear_comparison_cache();
        self.snapshot_value()
            .unwrap_or_else(|message| error_json_value(message))
    }

    fn active_command_log(&self) -> Result<&CommandLog, String> {
        self.command_log_for_sample(&self.sample_id)
    }

    fn active_analysis_log(&self) -> Result<&AnalysisActionLog, String> {
        self.analysis_log_for_sample(&self.sample_id)
    }

    fn active_view_log(&self) -> Result<&ViewActionLog, String> {
        self.view_log_for_sample(&self.sample_id)
    }

    fn active_sample_artifact(&self) -> Result<&DesktopSampleArtifact, String> {
        self.sample_artifact_for(&self.sample_id)
    }

    fn active_sample_group_label(&self) -> Option<String> {
        self.sample_info
            .get(&self.sample_id)
            .map(|info| info.group_label.clone())
    }

    fn active_processed_environment(
        &self,
    ) -> Result<(SampleFrame, SampleAnalysisProfile, u64, ReplayEnvironment), String> {
        self.processed_environment_for_sample(&self.sample_id)
    }

    fn active_replay_state(
        &self,
    ) -> Result<(SampleFrame, SampleAnalysisState, WorkspaceState, u64), String> {
        self.replay_state_for_sample(&self.sample_id)
    }

    fn command_log_for_sample(&self, sample_id: &str) -> Result<&CommandLog, String> {
        self.command_logs
            .get(sample_id)
            .ok_or_else(|| format!("missing command log for sample '{sample_id}'"))
    }

    fn analysis_log_for_sample(&self, sample_id: &str) -> Result<&AnalysisActionLog, String> {
        self.analysis_logs
            .get(sample_id)
            .ok_or_else(|| format!("missing analysis log for sample '{sample_id}'"))
    }

    fn view_log_for_sample(&self, sample_id: &str) -> Result<&ViewActionLog, String> {
        self.view_logs
            .get(sample_id)
            .ok_or_else(|| format!("missing view log for sample '{sample_id}'"))
    }

    fn sample_artifact_for(&self, sample_id: &str) -> Result<&DesktopSampleArtifact, String> {
        self.sample_artifacts
            .get(sample_id)
            .ok_or_else(|| format!("missing sample artifact for sample '{sample_id}'"))
    }

    /// Returns the compensated sample, profile, execution hash and a gating
    /// environment for replaying (extended) command logs of `sample_id`.
    fn processed_environment_for_sample(
        &self,
        sample_id: &str,
    ) -> Result<(SampleFrame, SampleAnalysisProfile, u64, ReplayEnvironment), String> {
        let replay = self.replay_frames_for_sample(sample_id)?;
        let environment = gating_environment(&replay.compensated, &replay.analysis_state.profile)?;
        Ok((
            replay.compensated,
            replay.analysis_state.profile,
            replay.execution_hash,
            environment,
        ))
    }

    /// `(compensated sample, analysis state, gating state, execution hash)`.
    /// Statistics are computed on the compensated sample (linear scale).
    fn replay_state_for_sample(
        &self,
        sample_id: &str,
    ) -> Result<(SampleFrame, SampleAnalysisState, WorkspaceState, u64), String> {
        let replay = self.replay_frames_for_sample(sample_id)?;
        Ok((
            replay.compensated,
            replay.analysis_state,
            replay.state,
            replay.execution_hash,
        ))
    }

    fn active_replay_frames(&self) -> Result<SampleReplay, String> {
        self.replay_frames_for_sample(&self.sample_id)
    }

    fn active_analysis_profile(&self) -> Result<SampleAnalysisProfile, String> {
        self.analysis_profile_for(&self.sample_id)
    }

    fn analysis_profile_for(&self, sample_id: &str) -> Result<SampleAnalysisProfile, String> {
        let artifact = self.sample_artifact_for(sample_id)?;
        let analysis_log = self.analysis_log_for_sample(sample_id)?;
        Ok(analysis_log
            .replay_state(
                artifact.raw_sample.sample_id(),
                &artifact.raw_sample,
                artifact.compensation.as_ref(),
                &artifact.default_transforms,
            )?
            .profile)
    }

    /// Copy of a sample's command log in which legacy unbound gates are bound
    /// to that sample's current transforms. Used before a log leaves its
    /// sample (templates), so it keeps meaning what the user saw.
    fn bound_command_log_for_sample(&self, sample_id: &str) -> Result<CommandLog, String> {
        let profile = self.analysis_profile_for(sample_id)?;
        let source_log = self.command_log_for_sample(sample_id)?;
        let mut bound_log = CommandLog::new();
        for record in source_log.records() {
            let command = bound_log
                .bind_command_transforms(record.command.clone(), |channel| {
                    profile.transform_for(channel)
                })
                .map_err(|error| error.to_string())?;
            bound_log.append(command);
        }
        Ok(bound_log)
    }

    fn replay_frames_for_sample(&self, sample_id: &str) -> Result<SampleReplay, String> {
        let artifact = self.sample_artifact_for(sample_id)?;
        let analysis_log = self.analysis_log_for_sample(sample_id)?;
        let analysis_state = analysis_log.replay_state(
            artifact.raw_sample.sample_id(),
            &artifact.raw_sample,
            artifact.compensation.as_ref(),
            &artifact.default_transforms,
        )?;
        let (compensated, display) = analysis_frames(
            &artifact.raw_sample,
            analysis_state.effective_compensation(artifact.compensation.as_ref()),
            &analysis_state.profile,
        )?;
        let environment = gating_environment(&compensated, &analysis_state.profile)?;
        let state = self
            .command_log_for_sample(sample_id)?
            .replay(&environment)
            .map_err(|error| error.to_string())?;

        let mut hasher = StableHasher::new();
        hasher.update_u64(analysis_log.execution_hash());
        hasher.update_u64(state.execution_hash);

        Ok(SampleReplay {
            compensated,
            display,
            analysis_state,
            state,
            execution_hash: hasher.finish_u64(),
        })
    }

    fn comparison_state_hash(&self) -> Result<u64, String> {
        let mut hasher = StableHasher::new();
        hasher.update_str(&self.sample_id);
        hasher.update_u64(self.derived_metric.stable_hash());
        hasher.update_u64(self.sample_order.len() as u64);

        for sample_id in &self.sample_order {
            hasher.update_str(sample_id);
            let artifact = self.sample_artifact_for(sample_id)?;
            let sample = &artifact.raw_sample;
            let info = self
                .sample_info
                .get(sample_id)
                .ok_or_else(|| format!("missing sample info '{}'", sample_id))?;
            hasher.update_u64(sample.fingerprint());
            hasher.update_u64(compensation_matrix_hash(artifact.compensation.as_ref()));
            hasher.update_u64(sample.event_count() as u64);
            hasher.update_u64(sample.channels().len() as u64);
            for channel in sample.channels() {
                hasher.update_str(channel);
            }
            hasher.update_str(&info.display_name);
            hasher.update_str(info.source_path.as_deref().unwrap_or(""));
            hasher.update_u64(info.source_data_set_index as u64);
            hasher.update_str(&info.group_label);
            hasher.update_u64(info.metadata.stable_hash());
            hasher.update_u64(self.command_log_for_sample(sample_id)?.execution_hash());
            hasher.update_u64(self.analysis_log_for_sample(sample_id)?.execution_hash());
        }

        Ok(hasher.finish_u64())
    }

    fn population_comparison_cache_key(&self, population_key: &str) -> Result<String, String> {
        let population_key = population_key.trim();
        if population_key.is_empty() {
            return Err("population comparison key cannot be empty".to_string());
        }

        Ok(format!(
            "{}|{}|{:016x}",
            self.sample_id,
            population_key,
            self.comparison_state_hash()?
        ))
    }

    fn population_comparison_snapshot(
        &mut self,
        population_key: &str,
    ) -> Result<PopulationComparisonSnapshot, String> {
        let population_key = population_key.trim();
        let cache_key = self.population_comparison_cache_key(population_key)?;
        if let Some(snapshot) = self.comparison_cache.get(&cache_key) {
            return Ok(snapshot.clone());
        }

        let (population_id, rows) = self.population_comparison_rows(population_key)?;
        let active_group_label = self
            .active_sample_group_label()
            .unwrap_or_else(default_group_label);
        let snapshot = PopulationComparisonSnapshot {
            population_key: population_key.to_string(),
            population_id,
            active_group_label,
            rows,
        };

        if self.comparison_cache.len() >= COMPARISON_CACHE_LIMIT {
            self.comparison_cache.clear();
        }
        self.comparison_cache.insert(cache_key, snapshot.clone());

        Ok(snapshot)
    }

    fn population_comparison_rows(
        &self,
        population_key: &str,
    ) -> Result<(String, Vec<PopulationComparisonRow>), String> {
        let (active_sample, _, active_state, _) = self.active_replay_state()?;
        let active_stats =
            find_population_stats_for_key(&active_sample, &active_state, population_key)?
                .ok_or_else(|| {
                    format!(
                        "active sample '{}' does not contain population '{}'",
                        self.sample_id, population_key
                    )
                })?;
        let population_id = active_stats.population_id.clone();
        let baseline_frequency_of_all = active_stats.frequency_of_all;
        let baseline_frequency_of_parent = active_stats.frequency_of_parent;
        let baseline_metric = evaluate_derived_metric(
            &active_sample,
            &active_state,
            population_key,
            &self.derived_metric,
        );
        let baseline_metric_value = baseline_metric.value;

        let mut rows = Vec::with_capacity(self.sample_order.len());
        for sample_id in &self.sample_order {
            let sample_info = self
                .sample_info
                .get(sample_id)
                .ok_or_else(|| format!("missing sample info '{}'", sample_id))?;
            let (processed_sample, _, state, _) = self.replay_state_for_sample(sample_id)?;
            let stats = find_population_stats_for_key(&processed_sample, &state, population_key)?;
            let metric = evaluate_derived_metric(
                &processed_sample,
                &state,
                population_key,
                &self.derived_metric,
            );
            match stats {
                Some(stats) => rows.push(PopulationComparisonRow {
                    sample_id: sample_id.clone(),
                    display_name: sample_info.display_name.clone(),
                    source_path: sample_info.source_path.clone(),
                    group_label: sample_info.group_label.clone(),
                    metadata: sample_info.metadata.clone(),
                    is_active_sample: sample_id == &self.sample_id,
                    status: "available".to_string(),
                    matched_events: Some(stats.matched_events),
                    parent_events: Some(stats.parent_events),
                    frequency_of_all: Some(stats.frequency_of_all),
                    frequency_of_parent: Some(stats.frequency_of_parent),
                    delta_frequency_of_all: Some(
                        stats.frequency_of_all - baseline_frequency_of_all,
                    ),
                    delta_frequency_of_parent: Some(
                        stats.frequency_of_parent - baseline_frequency_of_parent,
                    ),
                    derived_metric_status: metric.status,
                    derived_metric_value: metric.value,
                    derived_metric_delta_value: match (metric.value, baseline_metric_value) {
                        (Some(value), Some(baseline)) => Some(value - baseline),
                        _ => None,
                    },
                    derived_metric_message: metric.message,
                }),
                None => rows.push(PopulationComparisonRow {
                    sample_id: sample_id.clone(),
                    display_name: sample_info.display_name.clone(),
                    source_path: sample_info.source_path.clone(),
                    group_label: sample_info.group_label.clone(),
                    metadata: sample_info.metadata.clone(),
                    is_active_sample: sample_id == &self.sample_id,
                    status: "missing".to_string(),
                    matched_events: None,
                    parent_events: None,
                    frequency_of_all: None,
                    frequency_of_parent: None,
                    delta_frequency_of_all: None,
                    delta_frequency_of_parent: None,
                    derived_metric_status: "missing_population".to_string(),
                    derived_metric_value: None,
                    derived_metric_delta_value: None,
                    derived_metric_message: Some(
                        "This population is not present in the current gate history for this sample."
                            .to_string(),
                    ),
                }),
            }
        }

        Ok((population_id, rows))
    }

    fn template_log_for_target(
        &self,
        source_sample_id: &str,
        target_sample_id: &str,
    ) -> Result<CommandLog, String> {
        let source_log = self.bound_command_log_for_sample(source_sample_id)?;
        Ok(remap_command_log_to_sample(&source_log, target_sample_id))
    }

    fn gate_template_readiness_json(&self) -> Result<JsonValue, String> {
        let source_sample_id = self.sample_id.clone();
        let source_log = self.command_log_for_sample(&source_sample_id)?;
        let source_info = self
            .sample_info
            .get(&source_sample_id)
            .ok_or_else(|| format!("missing sample info '{}'", source_sample_id))?;
        let target_sample_count = self
            .sample_order
            .iter()
            .filter(|sample_id| sample_id.as_str() != source_sample_id)
            .count();

        if self.sample_order.len() < 2 {
            return Ok(JsonValue::object([
                ("status", JsonValue::String("single_sample".to_string())),
                (
                    "message",
                    JsonValue::String(
                        "Load at least two samples to preview gate-template readiness.".to_string(),
                    ),
                ),
                ("source_sample_id", JsonValue::String(source_sample_id)),
                (
                    "source_display_name",
                    JsonValue::String(source_info.display_name.clone()),
                ),
                (
                    "command_count",
                    JsonValue::Number(source_log.records().len() as f64),
                ),
                (
                    "target_sample_count",
                    JsonValue::Number(target_sample_count as f64),
                ),
                ("compatible_target_count", JsonValue::Number(0.0)),
                ("incompatible_target_count", JsonValue::Number(0.0)),
                ("samples", JsonValue::Array(Vec::new())),
            ]));
        }

        if source_log.is_empty() {
            return Ok(JsonValue::object([
                ("status", JsonValue::String("empty".to_string())),
                (
                    "message",
                    JsonValue::String(
                        "Draw at least one gate on the active sample before applying a template."
                            .to_string(),
                    ),
                ),
                ("source_sample_id", JsonValue::String(source_sample_id)),
                (
                    "source_display_name",
                    JsonValue::String(source_info.display_name.clone()),
                ),
                ("command_count", JsonValue::Number(0.0)),
                (
                    "target_sample_count",
                    JsonValue::Number(target_sample_count as f64),
                ),
                ("compatible_target_count", JsonValue::Number(0.0)),
                (
                    "incompatible_target_count",
                    JsonValue::Number(target_sample_count as f64),
                ),
                ("samples", JsonValue::Array(Vec::new())),
            ]));
        }

        let mut compatible_target_count = 0usize;
        let mut incompatible_target_count = 0usize;
        let mut rows = Vec::new();
        for target_sample_id in self
            .sample_order
            .iter()
            .filter(|sample_id| sample_id.as_str() != source_sample_id)
        {
            let target_info = self
                .sample_info
                .get(target_sample_id)
                .ok_or_else(|| format!("missing sample info '{}'", target_sample_id))?;
            let status_message = match self
                .template_log_for_target(&source_sample_id, target_sample_id)
            {
                Ok(next_log) => match self.processed_environment_for_sample(target_sample_id) {
                    Ok((_, _, _, replay_environment)) => match next_log.replay(&replay_environment)
                    {
                        Ok(_) => {
                            compatible_target_count += 1;
                            (
                                "compatible".to_string(),
                                "Template can replay on this sample.".to_string(),
                            )
                        }
                        Err(error) => {
                            incompatible_target_count += 1;
                            (
                                "incompatible".to_string(),
                                format!("Template replay failed: {error}"),
                            )
                        }
                    },
                    Err(message) => {
                        incompatible_target_count += 1;
                        (
                            "incompatible".to_string(),
                            format!("Sample preprocessing failed: {message}"),
                        )
                    }
                },
                Err(message) => {
                    incompatible_target_count += 1;
                    ("incompatible".to_string(), message)
                }
            };

            rows.push(JsonValue::object([
                ("sample_id", JsonValue::String(target_sample_id.clone())),
                (
                    "display_name",
                    JsonValue::String(target_info.display_name.clone()),
                ),
                (
                    "group_label",
                    JsonValue::String(target_info.group_label.clone()),
                ),
                ("metadata", target_info.metadata.to_json_value()),
                ("status", JsonValue::String(status_message.0)),
                ("message", JsonValue::String(status_message.1)),
            ]));
        }

        let status = if compatible_target_count == target_sample_count {
            "ready"
        } else if compatible_target_count > 0 {
            "partial"
        } else {
            "blocked"
        };
        let message = match status {
            "ready" => "The active gate template can replay on every other loaded sample.",
            "partial" => {
                "Only some target samples can accept the active gate template. Review mismatches before applying."
            }
            _ => "The active gate template cannot replay on the currently loaded target samples.",
        };

        Ok(JsonValue::object([
            ("status", JsonValue::String(status.to_string())),
            ("message", JsonValue::String(message.to_string())),
            ("source_sample_id", JsonValue::String(source_sample_id)),
            (
                "source_display_name",
                JsonValue::String(source_info.display_name.clone()),
            ),
            (
                "command_count",
                JsonValue::Number(source_log.records().len() as f64),
            ),
            (
                "target_sample_count",
                JsonValue::Number(target_sample_count as f64),
            ),
            (
                "compatible_target_count",
                JsonValue::Number(compatible_target_count as f64),
            ),
            (
                "incompatible_target_count",
                JsonValue::Number(incompatible_target_count as f64),
            ),
            ("samples", JsonValue::Array(rows)),
        ]))
    }

    fn workspace_document_json(&self) -> Result<JsonValue, String> {
        self.workspace_document_json_with_sources(&BTreeMap::new(), &BTreeMap::new())
    }

    fn workspace_document_json_with_sources(
        &self,
        source_overrides: &BTreeMap<String, WorkspaceSampleSource>,
        source_byte_integrity: &BTreeMap<String, SourceByteIntegrity>,
    ) -> Result<JsonValue, String> {
        let mut command_logs = BTreeMap::new();
        let mut analysis_logs = BTreeMap::new();
        let mut view_logs = BTreeMap::new();
        let mut redo_stacks = BTreeMap::new();
        let mut samples = Vec::with_capacity(self.sample_order.len());

        for sample_id in &self.sample_order {
            let info = self
                .sample_info
                .get(sample_id)
                .ok_or_else(|| format!("missing sample info for '{sample_id}'"))?;
            let command_log = self
                .command_logs
                .get(sample_id)
                .ok_or_else(|| format!("missing command log for '{sample_id}'"))?;
            let analysis_log = self
                .analysis_logs
                .get(sample_id)
                .ok_or_else(|| format!("missing analysis log for '{sample_id}'"))?;
            let view_log = self
                .view_logs
                .get(sample_id)
                .ok_or_else(|| format!("missing view log for '{sample_id}'"))?;
            let redo_stack = self
                .redo_stacks
                .get(sample_id)
                .ok_or_else(|| format!("missing redo stack for '{sample_id}'"))?;
            let artifact = self
                .sample_artifacts
                .get(sample_id)
                .ok_or_else(|| format!("missing sample artifact for '{sample_id}'"))?;

            samples.push(workspace_sample_json(
                sample_id,
                info,
                source_overrides.get(sample_id),
                &artifact.raw_sample,
                artifact.compensation.as_ref(),
                &artifact.acquisition,
                source_byte_integrity.get(sample_id),
            ));
            command_logs.insert(
                sample_id.clone(),
                JsonValue::parse(&command_log.to_json()).map_err(|error| error.to_string())?,
            );
            analysis_logs.insert(sample_id.clone(), analysis_log.to_json_value());
            view_logs.insert(sample_id.clone(), view_log.to_json_value());
            redo_stacks.insert(
                sample_id.clone(),
                JsonValue::Array(
                    redo_stack
                        .iter()
                        .map(Command::to_json_value)
                        .collect::<Vec<_>>(),
                ),
            );
        }

        Ok(JsonValue::object([
            ("kind", JsonValue::String("parallax_workspace".to_string())),
            ("version", JsonValue::Number(1.0)),
            (
                "active_sample_id",
                JsonValue::String(self.sample_id.clone()),
            ),
            ("samples", JsonValue::Array(samples)),
            ("derived_metric", self.derived_metric.to_json_value()),
            ("command_logs", JsonValue::Object(command_logs)),
            ("analysis_logs", JsonValue::Object(analysis_logs)),
            ("view_logs", JsonValue::Object(view_logs)),
            ("redo_stacks", JsonValue::Object(redo_stacks)),
        ]))
    }
}

struct ImportedSession {
    environment: ReplayEnvironment,
    sample_artifacts: BTreeMap<String, DesktopSampleArtifact>,
    active_sample_id: String,
    sample_order: Vec<String>,
    sample_info: BTreeMap<String, DesktopSampleInfo>,
    derived_metric: DerivedMetricDefinition,
    command_logs: BTreeMap<String, CommandLog>,
    analysis_logs: BTreeMap<String, AnalysisActionLog>,
    view_logs: BTreeMap<String, ViewActionLog>,
    redo_stacks: BTreeMap<String, Vec<Command>>,
}

impl ImportedSession {
    fn from_paths(paths: &[String]) -> Result<Self, String> {
        if paths.is_empty() {
            return Err("import requires at least one .fcs file".to_string());
        }

        let mut environment = ReplayEnvironment::new();
        let mut sample_artifacts = BTreeMap::new();
        let mut sample_order = Vec::new();
        let mut sample_info = BTreeMap::new();
        let mut command_logs = BTreeMap::new();
        let mut analysis_logs = BTreeMap::new();
        let mut view_logs = BTreeMap::new();
        let mut redo_stacks = BTreeMap::new();

        for path in paths {
            let bytes = fs::read(path)
                .map_err(|error| format!("failed to read FCS file '{}': {error}", path))?;
            let parsed_data_sets = parse_fcs_data_sets_for_import(path, &bytes)?;
            let data_set_count = parsed_data_sets.len();
            for (data_set_index, parsed) in parsed_data_sets.into_iter().enumerate() {
                let sample_id =
                    next_sample_id_for_data_set(path, data_set_index, data_set_count, &sample_info);
                let compensation = parsed.compensation.clone();
                let acquisition = parsed.acquisition.clone();
                let display_name = sample_display_name_for_data_set(
                    path,
                    data_set_index,
                    data_set_count,
                    &acquisition,
                );
                let metadata = SampleMetadata::from_acquisition(&acquisition);
                let fcs_channels = parsed.channels.clone();
                let data_type = parsed.data_type;
                let sample = parsed
                    .into_sample_frame(sample_id.clone())
                    .map_err(|error| {
                        format!(
                            "failed to convert FCS file '{}' data set #{}: {error}",
                            path,
                            data_set_index + 1
                        )
                    })?;

                environment.insert_sample(sample.clone()).map_err(|error| {
                    format!(
                        "failed to import sample '{}' data set #{}: {error}",
                        path,
                        data_set_index + 1
                    )
                })?;
                sample_artifacts.insert(
                    sample_id.clone(),
                    DesktopSampleArtifact {
                        default_transforms: default_display_transforms(
                            &fcs_channels,
                            data_type,
                            sample.channels(),
                        ),
                        raw_sample: sample,
                        compensation,
                        acquisition,
                    },
                );
                sample_order.push(sample_id.clone());
                sample_info.insert(
                    sample_id.clone(),
                    DesktopSampleInfo {
                        display_name,
                        source_path: Some(path.clone()),
                        source_data_set_index: data_set_index,
                        group_label: default_group_label(),
                        metadata,
                    },
                );
                command_logs.insert(sample_id.clone(), CommandLog::new());
                analysis_logs.insert(sample_id.clone(), AnalysisActionLog::new());
                view_logs.insert(sample_id.clone(), ViewActionLog::new());
                redo_stacks.insert(sample_id, Vec::new());
            }
        }

        let active_sample_id = sample_order
            .first()
            .cloned()
            .ok_or_else(|| "import did not produce any samples".to_string())?;
        let derived_metric = default_derived_metric_for_sample(
            sample_artifacts
                .get(&active_sample_id)
                .map(|artifact| &artifact.raw_sample),
        );

        Ok(Self {
            environment,
            sample_artifacts,
            active_sample_id,
            sample_order,
            sample_info,
            derived_metric,
            command_logs,
            analysis_logs,
            view_logs,
            redo_stacks,
        })
    }

    fn from_workspace_document(workspace: WorkspaceDocument) -> Result<Self, String> {
        let mut environment = ReplayEnvironment::new();
        let mut sample_artifacts = BTreeMap::new();
        let mut sample_order = Vec::with_capacity(workspace.sample_specs.len());
        let mut sample_info = BTreeMap::new();

        for spec in &workspace.sample_specs {
            let artifact = load_sample_artifact_from_source(
                &spec.source,
                spec.source_data_set_index,
                &spec.id,
                spec.integrity.as_ref(),
            )?;
            environment
                .insert_sample(artifact.raw_sample.clone())
                .map_err(|error| {
                    format!("failed to load workspace sample '{}': {error}", spec.id)
                })?;
            sample_artifacts.insert(spec.id.clone(), artifact);
            sample_order.push(spec.id.clone());
            sample_info.insert(
                spec.id.clone(),
                DesktopSampleInfo {
                    display_name: spec.display_name.clone(),
                    source_path: spec.source.path().map(str::to_string),
                    source_data_set_index: spec.source_data_set_index,
                    group_label: normalize_group_label(&spec.group_label),
                    metadata: spec.metadata.clone(),
                },
            );
        }

        for sample_id in &sample_order {
            let artifact = sample_artifacts
                .get(sample_id)
                .ok_or_else(|| format!("missing sample artifact for '{sample_id}'"))?;
            let analysis_log = workspace
                .analysis_logs
                .get(sample_id)
                .ok_or_else(|| format!("missing analysis log for sample '{sample_id}'"))?;
            let view_log = workspace
                .view_logs
                .get(sample_id)
                .ok_or_else(|| format!("missing view log for sample '{sample_id}'"))?;
            let analysis_state = analysis_log.replay_state(
                sample_id,
                &artifact.raw_sample,
                artifact.compensation.as_ref(),
                &artifact.default_transforms,
            )?;
            let (compensated_sample, processed_sample) = analysis_frames(
                &artifact.raw_sample,
                analysis_state.effective_compensation(artifact.compensation.as_ref()),
                &analysis_state.profile,
            )?;
            let replay_environment =
                gating_environment(&compensated_sample, &analysis_state.profile)?;
            let log = workspace
                .command_logs
                .get(sample_id)
                .ok_or_else(|| format!("missing command log for sample '{sample_id}'"))?;
            let state = log.replay(&replay_environment).map_err(|error| {
                format!("failed to replay command log for sample '{sample_id}': {error}")
            })?;
            let plot_specs = default_plot_specs(&processed_sample);
            view_log.replay_ranges(sample_id, &processed_sample, &state, &plot_specs)?;
        }

        Ok(Self {
            environment,
            sample_artifacts,
            active_sample_id: workspace.active_sample_id,
            sample_order,
            sample_info,
            derived_metric: workspace.derived_metric,
            command_logs: workspace.command_logs,
            analysis_logs: workspace.analysis_logs,
            view_logs: workspace.view_logs,
            redo_stacks: workspace.redo_stacks,
        })
    }
}

impl WorkspaceDocument {
    fn from_json_str(input: &str) -> Result<Self, String> {
        let value = JsonValue::parse(input).map_err(|error| error.to_string())?;
        Self::from_json_value(&value)
    }

    fn resolve_relative_sources(&mut self, base_dir: &Path) {
        for spec in &mut self.sample_specs {
            let WorkspaceSampleSource::FcsFile(path) = &mut spec.source else {
                continue;
            };
            let source_path = Path::new(path);
            if source_path.is_relative() {
                *path = base_dir.join(source_path).to_string_lossy().to_string();
            }
        }
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        if value.get("kind").and_then(JsonValue::as_str) != Some("parallax_workspace") {
            return Err("workspace document kind must be 'parallax_workspace'".to_string());
        }

        if value.get("version").and_then(JsonValue::as_u64) != Some(1) {
            return Err("workspace document version must be 1".to_string());
        }

        let samples_value = value
            .get("samples")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| "workspace document must contain a samples array".to_string())?;
        if samples_value.is_empty() {
            return Err("workspace document must contain at least one sample".to_string());
        }

        let mut sample_specs = Vec::with_capacity(samples_value.len());
        for sample_value in samples_value {
            let spec = WorkspaceSampleSpec::from_json_value(sample_value)?;
            if sample_specs
                .iter()
                .any(|existing: &WorkspaceSampleSpec| existing.id == spec.id)
            {
                return Err(format!(
                    "workspace contains duplicate sample id '{}'",
                    spec.id
                ));
            }
            sample_specs.push(spec);
        }

        let command_logs_object = value
            .get("command_logs")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| "workspace document must contain a command_logs object".to_string())?;
        let derived_metric = match value.get("derived_metric") {
            Some(value) => DerivedMetricDefinition::from_json_value(value)?,
            None => default_derived_metric_for_sample(None),
        };
        let analysis_logs_object = value.get("analysis_logs").and_then(JsonValue::as_object);
        let view_logs_object = value.get("view_logs").and_then(JsonValue::as_object);
        let redo_stacks_object = value
            .get("redo_stacks")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| "workspace document must contain a redo_stacks object".to_string())?;

        for sample_id in command_logs_object.keys() {
            if !sample_specs.iter().any(|spec| spec.id == *sample_id) {
                return Err(format!(
                    "workspace command_logs contains unknown sample '{}'",
                    sample_id
                ));
            }
        }
        if let Some(analysis_logs_object) = analysis_logs_object {
            for sample_id in analysis_logs_object.keys() {
                if !sample_specs.iter().any(|spec| spec.id == *sample_id) {
                    return Err(format!(
                        "workspace analysis_logs contains unknown sample '{}'",
                        sample_id
                    ));
                }
            }
        }
        if let Some(view_logs_object) = view_logs_object {
            for sample_id in view_logs_object.keys() {
                if !sample_specs.iter().any(|spec| spec.id == *sample_id) {
                    return Err(format!(
                        "workspace view_logs contains unknown sample '{}'",
                        sample_id
                    ));
                }
            }
        }
        for sample_id in redo_stacks_object.keys() {
            if !sample_specs.iter().any(|spec| spec.id == *sample_id) {
                return Err(format!(
                    "workspace redo_stacks contains unknown sample '{}'",
                    sample_id
                ));
            }
        }

        let mut command_logs = BTreeMap::new();
        let mut analysis_logs = BTreeMap::new();
        let mut view_logs = BTreeMap::new();
        let mut redo_stacks = BTreeMap::new();
        for spec in &sample_specs {
            let log_json = command_logs_object
                .get(&spec.id)
                .cloned()
                .unwrap_or_else(|| JsonValue::Array(Vec::new()))
                .stringify_canonical();
            let command_log = CommandLog::from_json(&log_json).map_err(|error| {
                format!("invalid command log for sample '{}': {error}", spec.id)
            })?;
            for record in command_log.records() {
                if record.command.sample_id() != spec.id {
                    return Err(format!(
                        "command log for sample '{}' contains command for '{}'",
                        spec.id,
                        record.command.sample_id()
                    ));
                }
            }
            command_logs.insert(spec.id.clone(), command_log);

            let analysis_log = match analysis_logs_object.and_then(|object| object.get(&spec.id)) {
                Some(value) => AnalysisActionLog::from_json_value(value).map_err(|error| {
                    format!("invalid analysis log for sample '{}': {error}", spec.id)
                })?,
                None => AnalysisActionLog::new(),
            };
            for record in analysis_log.records() {
                if record.action.sample_id() != spec.id {
                    return Err(format!(
                        "analysis log for sample '{}' contains action for '{}'",
                        spec.id,
                        record.action.sample_id()
                    ));
                }
            }
            analysis_logs.insert(spec.id.clone(), analysis_log);

            let view_log = match view_logs_object.and_then(|object| object.get(&spec.id)) {
                Some(value) => ViewActionLog::from_json_value(value).map_err(|error| {
                    format!("invalid view log for sample '{}': {error}", spec.id)
                })?,
                None => ViewActionLog::new(),
            };
            for record in view_log.records() {
                if record.action.sample_id() != spec.id {
                    return Err(format!(
                        "view log for sample '{}' contains action for '{}'",
                        spec.id,
                        record.action.sample_id()
                    ));
                }
            }
            view_logs.insert(spec.id.clone(), view_log);

            let redo_values = match redo_stacks_object.get(&spec.id) {
                Some(value) => value.as_array().ok_or_else(|| {
                    format!("redo stack for sample '{}' must be an array", spec.id)
                })?,
                None => &[],
            };
            let mut redo_stack = Vec::with_capacity(redo_values.len());
            for command_value in redo_values {
                let command = Command::from_json_value(command_value).map_err(|error| {
                    format!("invalid redo command for sample '{}': {error}", spec.id)
                })?;
                if command.sample_id() != spec.id {
                    return Err(format!(
                        "redo stack for sample '{}' contains command for '{}'",
                        spec.id,
                        command.sample_id()
                    ));
                }
                redo_stack.push(command);
            }
            redo_stacks.insert(spec.id.clone(), redo_stack);
        }

        let active_sample_id = value
            .get("active_sample_id")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "workspace document is missing active_sample_id".to_string())?
            .to_string();
        if !sample_specs.iter().any(|spec| spec.id == active_sample_id) {
            return Err(format!(
                "workspace active sample '{}' is not defined in samples",
                active_sample_id
            ));
        }

        Ok(Self {
            active_sample_id,
            sample_specs,
            derived_metric,
            command_logs,
            analysis_logs,
            view_logs,
            redo_stacks,
        })
    }
}

impl WorkspaceSampleSpec {
    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let id = value
            .get("id")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "workspace sample is missing id".to_string())?
            .to_string();
        let display_name = value
            .get("display_name")
            .and_then(JsonValue::as_str)
            .unwrap_or(&id)
            .to_string();
        let group_label = value
            .get("group_label")
            .and_then(JsonValue::as_str)
            .map(normalize_group_label)
            .unwrap_or_else(default_group_label);
        let metadata = match value.get("metadata") {
            Some(JsonValue::Null) | None => SampleMetadata::default(),
            Some(value) => SampleMetadata::from_json_value(value)?,
        };
        let source_kind = value
            .get("source_kind")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("workspace sample '{}' is missing source_kind", id))?;
        let source_path = match value.get("source_path") {
            Some(JsonValue::Null) | None => None,
            Some(JsonValue::String(path)) => Some(path.clone()),
            _ => {
                return Err(format!(
                    "workspace sample '{}' has an invalid source_path",
                    id
                ));
            }
        };

        let source = match source_kind {
            "embedded_demo" => WorkspaceSampleSource::EmbeddedDemo,
            "fcs_file" => WorkspaceSampleSource::FcsFile(
                source_path
                    .ok_or_else(|| format!("workspace sample '{}' is missing source_path", id))?,
            ),
            other => {
                return Err(format!(
                    "workspace sample '{}' has unknown source_kind '{}'",
                    id, other
                ));
            }
        };
        let source_data_set_index = match value.get("source_data_set_index") {
            Some(JsonValue::Null) | None => 0,
            Some(value) => value.as_u64().ok_or_else(|| {
                format!(
                    "workspace sample '{}' has an invalid source_data_set_index",
                    id
                )
            })? as usize,
        };

        Ok(Self {
            id,
            display_name,
            group_label,
            metadata,
            source,
            source_data_set_index,
            integrity: match value.get("integrity") {
                Some(JsonValue::Null) | None => None,
                Some(value) => Some(WorkspaceSampleIntegrity::from_json_value(value)?),
            },
        })
    }
}

impl WorkspaceSampleIntegrity {
    fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let sample_fingerprint = value
            .get("sample_fingerprint")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "workspace sample integrity is missing sample_fingerprint".to_string())
            .and_then(|value| parse_hex_u64(value, "sample_fingerprint"))?;
        let compensation_hash = value
            .get("compensation_hash")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "workspace sample integrity is missing compensation_hash".to_string())
            .and_then(|value| parse_hex_u64(value, "compensation_hash"))?;
        let acquisition_hash = match value.get("acquisition_hash") {
            Some(JsonValue::Null) | None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        "workspace sample integrity has invalid acquisition_hash".to_string()
                    })
                    .and_then(|value| parse_hex_u64(value, "acquisition_hash"))?,
            ),
        };
        let source_byte_count = match value.get("source_byte_count") {
            Some(JsonValue::Null) | None => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                "workspace sample integrity has invalid source_byte_count".to_string()
            })?),
        };
        let source_stable_hash = match value.get("source_stable_hash") {
            Some(JsonValue::Null) | None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        "workspace sample integrity has invalid source_stable_hash".to_string()
                    })
                    .and_then(|value| parse_hex_u64(value, "source_stable_hash"))?,
            ),
        };

        Ok(Self {
            sample_fingerprint,
            compensation_hash,
            acquisition_hash,
            source_byte_count,
            source_stable_hash,
        })
    }
}

impl WorkspaceSampleSource {
    fn kind_name(&self) -> &'static str {
        match self {
            Self::EmbeddedDemo => "embedded_demo",
            Self::FcsFile(_) => "fcs_file",
        }
    }

    fn path(&self) -> Option<&str> {
        match self {
            Self::EmbeddedDemo => None,
            Self::FcsFile(path) => Some(path),
        }
    }
}

pub fn bootstrap_json_string() -> String {
    match DesktopSession::new().and_then(|session| session.snapshot_value()) {
        Ok(value) => value.stringify_canonical(),
        Err(message) => error_json_value(message).stringify_canonical(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_bootstrap_json() -> *mut c_char {
    payload_to_ptr(bootstrap_json_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_new() -> *mut DesktopSession {
    match catch_unwind(AssertUnwindSafe(DesktopSession::new)) {
        Ok(Ok(session)) => Box::into_raw(Box::new(session)),
        Ok(Err(_)) | Err(_) => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_snapshot_json(
    session: *mut DesktopSession,
) -> *mut c_char {
    with_session_payload(session, |session| session.snapshot_value())
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_dispatch_json(
    session: *mut DesktopSession,
    command_json: *const c_char,
) -> *mut c_char {
    if command_json.is_null() {
        return payload_to_ptr(
            error_json_value("command json pointer was null").stringify_canonical(),
        );
    }

    let command_json = unsafe { CStr::from_ptr(command_json) };
    match command_json.to_str() {
        Ok(command_json) => {
            with_session_payload(session, |session| Ok(session.dispatch_json(command_json)))
        }
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_reset(session: *mut DesktopSession) -> *mut c_char {
    with_session_payload(session, |session| Ok(session.reset()))
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_undo(session: *mut DesktopSession) -> *mut c_char {
    with_session_payload(session, |session| Ok(session.undo()))
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_redo(session: *mut DesktopSession) -> *mut c_char {
    with_session_payload(session, |session| Ok(session.redo()))
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_import_fcs_json(
    session: *mut DesktopSession,
    file_paths_json: *const c_char,
) -> *mut c_char {
    if file_paths_json.is_null() {
        return payload_to_ptr(
            error_json_value("file path json pointer was null").stringify_canonical(),
        );
    }

    let file_paths_json = unsafe { CStr::from_ptr(file_paths_json) };
    match file_paths_json.to_str() {
        Ok(file_paths_json) => with_session_payload(session, |session| {
            Ok(session.import_fcs_json(file_paths_json))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_select_sample(
    session: *mut DesktopSession,
    sample_id: *const c_char,
) -> *mut c_char {
    if sample_id.is_null() {
        return payload_to_ptr(
            error_json_value("sample id pointer was null").stringify_canonical(),
        );
    }

    let sample_id = unsafe { CStr::from_ptr(sample_id) };
    match sample_id.to_str() {
        Ok(sample_id) => {
            with_session_payload(session, |session| Ok(session.select_sample(sample_id)))
        }
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_save_workspace(
    session: *mut DesktopSession,
    workspace_path: *const c_char,
) -> *mut c_char {
    if workspace_path.is_null() {
        return payload_to_ptr(
            error_json_value("workspace path pointer was null").stringify_canonical(),
        );
    }

    let workspace_path = unsafe { CStr::from_ptr(workspace_path) };
    match workspace_path.to_str() {
        Ok(workspace_path) => {
            with_session_payload(
                session,
                |session| Ok(session.save_workspace(workspace_path)),
            )
        }
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_save_workspace_bundle(
    session: *mut DesktopSession,
    bundle_path: *const c_char,
) -> *mut c_char {
    if bundle_path.is_null() {
        return payload_to_ptr(
            error_json_value("workspace bundle path pointer was null").stringify_canonical(),
        );
    }

    let bundle_path = unsafe { CStr::from_ptr(bundle_path) };
    match bundle_path.to_str() {
        Ok(bundle_path) => with_session_payload(session, |session| {
            Ok(session.save_workspace_bundle(bundle_path))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_load_workspace(
    session: *mut DesktopSession,
    workspace_path: *const c_char,
) -> *mut c_char {
    if workspace_path.is_null() {
        return payload_to_ptr(
            error_json_value("workspace path pointer was null").stringify_canonical(),
        );
    }

    let workspace_path = unsafe { CStr::from_ptr(workspace_path) };
    match workspace_path.to_str() {
        Ok(workspace_path) => {
            with_session_payload(
                session,
                |session| Ok(session.load_workspace(workspace_path)),
            )
        }
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_load_workspace_bundle(
    session: *mut DesktopSession,
    bundle_path: *const c_char,
) -> *mut c_char {
    if bundle_path.is_null() {
        return payload_to_ptr(
            error_json_value("workspace bundle path pointer was null").stringify_canonical(),
        );
    }

    let bundle_path = unsafe { CStr::from_ptr(bundle_path) };
    match bundle_path.to_str() {
        Ok(bundle_path) => with_session_payload(session, |session| {
            Ok(session.load_workspace_bundle(bundle_path))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_export_stats_csv(
    session: *mut DesktopSession,
    export_path: *const c_char,
) -> *mut c_char {
    if export_path.is_null() {
        return payload_to_ptr(
            error_json_value("stats export path pointer was null").stringify_canonical(),
        );
    }

    let export_path = unsafe { CStr::from_ptr(export_path) };
    match export_path.to_str() {
        Ok(export_path) => with_session_payload(session, |session| {
            Ok(session.export_population_stats_csv(export_path))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_apply_active_template_to_other_samples(
    session: *mut DesktopSession,
) -> *mut c_char {
    with_session_payload(session, |session| {
        Ok(session.apply_active_template_to_other_samples())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_save_active_gate_template(
    session: *mut DesktopSession,
    template_path: *const c_char,
) -> *mut c_char {
    if template_path.is_null() {
        return payload_to_ptr(
            error_json_value("gate template path pointer was null").stringify_canonical(),
        );
    }

    let template_path = unsafe { CStr::from_ptr(template_path) };
    match template_path.to_str() {
        Ok(template_path) => with_session_payload(session, |session| {
            Ok(session.save_active_gate_template(template_path))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_load_gate_template(
    session: *mut DesktopSession,
    template_path: *const c_char,
) -> *mut c_char {
    if template_path.is_null() {
        return payload_to_ptr(
            error_json_value("gate template path pointer was null").stringify_canonical(),
        );
    }

    let template_path = unsafe { CStr::from_ptr(template_path) };
    match template_path.to_str() {
        Ok(template_path) => with_session_payload(session, |session| {
            Ok(session.load_gate_template(template_path))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_export_batch_stats_csv(
    session: *mut DesktopSession,
    export_path: *const c_char,
) -> *mut c_char {
    if export_path.is_null() {
        return payload_to_ptr(
            error_json_value("batch stats export path pointer was null").stringify_canonical(),
        );
    }

    let export_path = unsafe { CStr::from_ptr(export_path) };
    match export_path.to_str() {
        Ok(export_path) => with_session_payload(session, |session| {
            Ok(session.export_batch_population_stats_csv(export_path))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_population_comparison_json(
    session: *mut DesktopSession,
    population_key: *const c_char,
) -> *mut c_char {
    if population_key.is_null() {
        return payload_to_ptr(
            error_json_value("population comparison key pointer was null").stringify_canonical(),
        );
    }

    let population_key = unsafe { CStr::from_ptr(population_key) };
    match population_key.to_str() {
        Ok(population_key) => with_session_payload(session, |session| {
            Ok(session.population_comparison(population_key))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_export_population_comparison_csv(
    session: *mut DesktopSession,
    population_key: *const c_char,
    export_path: *const c_char,
) -> *mut c_char {
    if population_key.is_null() {
        return payload_to_ptr(
            error_json_value("population comparison key pointer was null").stringify_canonical(),
        );
    }
    if export_path.is_null() {
        return payload_to_ptr(
            error_json_value("population comparison export path pointer was null")
                .stringify_canonical(),
        );
    }

    let population_key = unsafe { CStr::from_ptr(population_key) };
    let export_path = unsafe { CStr::from_ptr(export_path) };
    match (population_key.to_str(), export_path.to_str()) {
        (Ok(population_key), Ok(export_path)) => with_session_payload(session, |session| {
            Ok(session.export_population_comparison_csv(population_key, export_path))
        }),
        (Err(error), _) | (_, Err(error)) => {
            payload_to_ptr(error_json_value(error.to_string()).stringify_canonical())
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_export_population_group_summary_csv(
    session: *mut DesktopSession,
    population_key: *const c_char,
    export_path: *const c_char,
) -> *mut c_char {
    if population_key.is_null() {
        return payload_to_ptr(
            error_json_value("population group summary key pointer was null").stringify_canonical(),
        );
    }
    if export_path.is_null() {
        return payload_to_ptr(
            error_json_value("population group summary export path pointer was null")
                .stringify_canonical(),
        );
    }

    let population_key = unsafe { CStr::from_ptr(population_key) };
    let export_path = unsafe { CStr::from_ptr(export_path) };
    match (population_key.to_str(), export_path.to_str()) {
        (Ok(population_key), Ok(export_path)) => with_session_payload(session, |session| {
            Ok(session.export_population_group_summary_csv(population_key, export_path))
        }),
        (Err(error), _) | (_, Err(error)) => {
            payload_to_ptr(error_json_value(error.to_string()).stringify_canonical())
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_set_derived_metric_json(
    session: *mut DesktopSession,
    metric_json: *const c_char,
) -> *mut c_char {
    if metric_json.is_null() {
        return payload_to_ptr(
            error_json_value("derived metric json pointer was null").stringify_canonical(),
        );
    }

    let metric_json = unsafe { CStr::from_ptr(metric_json) };
    match metric_json.to_str() {
        Ok(metric_json) => with_session_payload(session, |session| {
            Ok(session.set_derived_metric_from_json(metric_json))
        }),
        Err(error) => payload_to_ptr(error_json_value(error.to_string()).stringify_canonical()),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_export_population_derived_metric_csv(
    session: *mut DesktopSession,
    population_key: *const c_char,
    export_path: *const c_char,
) -> *mut c_char {
    if population_key.is_null() {
        return payload_to_ptr(
            error_json_value("population derived metric key pointer was null")
                .stringify_canonical(),
        );
    }
    if export_path.is_null() {
        return payload_to_ptr(
            error_json_value("population derived metric export path pointer was null")
                .stringify_canonical(),
        );
    }

    let population_key = unsafe { CStr::from_ptr(population_key) };
    let export_path = unsafe { CStr::from_ptr(export_path) };
    match (population_key.to_str(), export_path.to_str()) {
        (Ok(population_key), Ok(export_path)) => with_session_payload(session, |session| {
            Ok(session.export_population_derived_metric_csv(population_key, export_path))
        }),
        (Err(error), _) | (_, Err(error)) => {
            payload_to_ptr(error_json_value(error.to_string()).stringify_canonical())
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_set_sample_group_label(
    session: *mut DesktopSession,
    sample_id: *const c_char,
    group_label: *const c_char,
) -> *mut c_char {
    if sample_id.is_null() {
        return payload_to_ptr(
            error_json_value("sample group label sample_id pointer was null").stringify_canonical(),
        );
    }
    if group_label.is_null() {
        return payload_to_ptr(
            error_json_value("sample group label pointer was null").stringify_canonical(),
        );
    }

    let sample_id = unsafe { CStr::from_ptr(sample_id) };
    let group_label = unsafe { CStr::from_ptr(group_label) };
    match (sample_id.to_str(), group_label.to_str()) {
        (Ok(sample_id), Ok(group_label)) => with_session_payload(session, |session| {
            Ok(session.set_sample_group_label(sample_id, group_label))
        }),
        (Err(error), _) | (_, Err(error)) => {
            payload_to_ptr(error_json_value(error.to_string()).stringify_canonical())
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn flowjoish_desktop_session_set_sample_metadata_json(
    session: *mut DesktopSession,
    sample_id: *const c_char,
    metadata_json: *const c_char,
) -> *mut c_char {
    if sample_id.is_null() {
        return payload_to_ptr(
            error_json_value("sample metadata sample_id pointer was null").stringify_canonical(),
        );
    }
    if metadata_json.is_null() {
        return payload_to_ptr(
            error_json_value("sample metadata json pointer was null").stringify_canonical(),
        );
    }

    let sample_id = unsafe { CStr::from_ptr(sample_id) };
    let metadata_json = unsafe { CStr::from_ptr(metadata_json) };
    match (sample_id.to_str(), metadata_json.to_str()) {
        (Ok(sample_id), Ok(metadata_json)) => with_session_payload(session, |session| {
            Ok(session.set_sample_metadata_from_json(sample_id, metadata_json))
        }),
        (Err(error), _) | (_, Err(error)) => {
            payload_to_ptr(error_json_value(error.to_string()).stringify_canonical())
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flowjoish_desktop_session_free(ptr: *mut DesktopSession) {
    if ptr.is_null() {
        return;
    }

    unsafe {
        drop(Box::from_raw(ptr));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn flowjoish_string_free(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }

    unsafe {
        drop(CString::from_raw(ptr));
    }
}

fn with_session_payload(
    session: *mut DesktopSession,
    f: impl FnOnce(&mut DesktopSession) -> Result<JsonValue, String>,
) -> *mut c_char {
    if session.is_null() {
        return payload_to_ptr(
            error_json_value("desktop session pointer was null").stringify_canonical(),
        );
    }

    let payload = match catch_unwind(AssertUnwindSafe(|| unsafe {
        let session = &mut *session;
        match f(session) {
            Ok(value) => value.stringify_canonical(),
            Err(message) => error_json_value(message).stringify_canonical(),
        }
    })) {
        Ok(payload) => payload,
        Err(_) => error_json_value("desktop bridge panicked").stringify_canonical(),
    };

    payload_to_ptr(payload)
}

fn payload_to_ptr(payload: String) -> *mut c_char {
    CString::new(payload)
        .expect("desktop bridge json should not contain NUL bytes")
        .into_raw()
}

fn error_json_value(message: impl Into<String>) -> JsonValue {
    JsonValue::object([
        ("status", JsonValue::String("error".to_string())),
        ("message", JsonValue::String(message.into())),
    ])
}

fn desktop_application_json() -> JsonValue {
    JsonValue::object([
        ("name", JsonValue::String("Parallax".to_string())),
        (
            "tagline",
            JsonValue::String("Fast, trustworthy, reproducible cytometry analysis".to_string()),
        ),
        (
            "desktop_host",
            JsonValue::String("Qt/QML desktop with a shared Rust engine".to_string()),
        ),
    ])
}

fn demo_sample(sample_id: String) -> Result<SampleFrame, String> {
    SampleFrame::new(
        sample_id,
        vec![
            "FSC-A".to_string(),
            "SSC-A".to_string(),
            "CD3".to_string(),
            "CD4".to_string(),
        ],
        vec![
            vec![10.0, 10.0, 1.0, 9.0],
            vec![20.0, 20.0, 5.0, 8.0],
            vec![30.0, 30.0, 9.0, 1.0],
            vec![80.0, 80.0, 4.0, 2.0],
        ],
    )
    .map_err(|error| error.to_string())
}

fn ground_rules_json() -> JsonValue {
    JsonValue::Array(
        [
            "One engine, everywhere",
            "Local-first always works",
            "Everything is replayable",
            "No silent AI actions",
            "Performance is a feature",
        ]
        .into_iter()
        .map(|value| JsonValue::String(value.to_string()))
        .collect(),
    )
}

fn sample_json(
    sample: &SampleFrame,
    sample_info: &DesktopSampleInfo,
    acquisition: &FcsAcquisitionMetadata,
    compensation: Option<&CompensationMatrix>,
    analysis_profile: &SampleAnalysisProfile,
    compensation_override_active: bool,
) -> JsonValue {
    JsonValue::object([
        ("id", JsonValue::String(sample.sample_id().to_string())),
        (
            "display_name",
            JsonValue::String(sample_info.display_name.clone()),
        ),
        (
            "group_label",
            JsonValue::String(sample_info.group_label.clone()),
        ),
        ("metadata", sample_info.metadata.to_json_value()),
        (
            "source_path",
            match &sample_info.source_path {
                Some(path) => JsonValue::String(path.clone()),
                None => JsonValue::Null,
            },
        ),
        (
            "source_data_set_index",
            JsonValue::Number(sample_info.source_data_set_index as f64),
        ),
        (
            "event_count",
            JsonValue::Number(sample.event_count() as f64),
        ),
        (
            "channel_count",
            JsonValue::Number(sample.channels().len() as f64),
        ),
        (
            "channels",
            JsonValue::Array(
                sample
                    .channels()
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        ),
        ("acquisition", acquisition_metadata_json(acquisition)),
        (
            "compensation_available",
            JsonValue::Bool(compensation.is_some()),
        ),
        (
            "compensation_enabled",
            JsonValue::Bool(analysis_profile.compensation_enabled),
        ),
        (
            "compensation_source_key",
            match compensation {
                Some(compensation) => JsonValue::String(compensation.source_key.clone()),
                None => JsonValue::Null,
            },
        ),
        (
            "compensation_override_active",
            JsonValue::Bool(compensation_override_active),
        ),
        (
            "compensation_qc",
            compensation_qc_json(
                sample,
                compensation,
                analysis_profile,
                compensation_override_active,
            ),
        ),
        ("assay_workflows", assay_workflows_json(sample)),
        (
            "channel_transforms",
            JsonValue::Array(
                sample
                    .channels()
                    .iter()
                    .map(|channel| {
                        let transform = analysis_profile.transform_for(channel);
                        JsonValue::object([
                            ("channel", JsonValue::String(channel.clone())),
                            ("kind", JsonValue::String(transform.kind_name().to_string())),
                            (
                                "cofactor",
                                match transform {
                                    ChannelTransform::Asinh { cofactor } => {
                                        JsonValue::Number(cofactor)
                                    }
                                    _ => JsonValue::Null,
                                },
                            ),
                            (
                                "decades",
                                match transform {
                                    ChannelTransform::Biexponential {
                                        positive_decades, ..
                                    }
                                    | ChannelTransform::Logicle {
                                        decades: positive_decades,
                                        ..
                                    } => JsonValue::Number(positive_decades),
                                    _ => JsonValue::Null,
                                },
                            ),
                            (
                                "negative_decades",
                                match transform {
                                    ChannelTransform::Biexponential {
                                        negative_decades, ..
                                    } => JsonValue::Number(negative_decades),
                                    _ => JsonValue::Null,
                                },
                            ),
                            (
                                "linear_width",
                                match transform {
                                    ChannelTransform::Logicle { linear_width, .. } => {
                                        JsonValue::Number(linear_width)
                                    }
                                    _ => JsonValue::Null,
                                },
                            ),
                            (
                                "width_basis",
                                match transform {
                                    ChannelTransform::Biexponential { width_basis, .. } => {
                                        JsonValue::Number(width_basis)
                                    }
                                    _ => JsonValue::Null,
                                },
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

fn acquisition_metadata_json(acquisition: &FcsAcquisitionMetadata) -> JsonValue {
    JsonValue::object([
        (
            "file_name",
            optional_string_json(acquisition.file_name.as_ref()),
        ),
        ("date", optional_string_json(acquisition.date.as_ref())),
        (
            "begin_time",
            optional_string_json(acquisition.begin_time.as_ref()),
        ),
        (
            "end_time",
            optional_string_json(acquisition.end_time.as_ref()),
        ),
        (
            "cytometer",
            optional_string_json(acquisition.cytometer.as_ref()),
        ),
        (
            "cytometer_serial_number",
            optional_string_json(acquisition.cytometer_serial_number.as_ref()),
        ),
        ("source", optional_string_json(acquisition.source.as_ref())),
        (
            "sample_id",
            optional_string_json(acquisition.sample_id.as_ref()),
        ),
        (
            "sample_number",
            optional_string_json(acquisition.sample_number.as_ref()),
        ),
        (
            "experiment",
            optional_string_json(acquisition.experiment.as_ref()),
        ),
        (
            "operator",
            optional_string_json(acquisition.operator.as_ref()),
        ),
        (
            "plate_id",
            optional_string_json(acquisition.plate_id.as_ref()),
        ),
        (
            "well_id",
            optional_string_json(acquisition.well_id.as_ref()),
        ),
    ])
}

fn assay_workflow_readiness_json(
    sample_order: &[String],
    sample_info: &BTreeMap<String, DesktopSampleInfo>,
    sample_artifacts: &BTreeMap<String, DesktopSampleArtifact>,
) -> JsonValue {
    let mut workflow_order = Vec::new();
    let mut readiness = BTreeMap::<String, AssayWorkflowReadinessAccumulator>::new();

    for sample_id in sample_order {
        let Some(info) = sample_info.get(sample_id) else {
            continue;
        };
        let Some(artifact) = sample_artifacts.get(sample_id) else {
            continue;
        };
        let workflows = assay_workflows_json(&artifact.raw_sample);
        let Some(workflows) = workflows.as_array() else {
            continue;
        };

        for workflow in workflows {
            let Some(workflow_id) = workflow.get("id").and_then(JsonValue::as_str) else {
                continue;
            };
            if workflow_id.is_empty() {
                continue;
            }
            let name = workflow
                .get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or(workflow_id);
            let status = workflow
                .get("status")
                .and_then(JsonValue::as_str)
                .unwrap_or("missing");
            if !readiness.contains_key(workflow_id) {
                workflow_order.push(workflow_id.to_string());
                readiness.insert(
                    workflow_id.to_string(),
                    AssayWorkflowReadinessAccumulator {
                        name: name.to_string(),
                        ..Default::default()
                    },
                );
            }

            let row = readiness
                .get_mut(workflow_id)
                .expect("workflow accumulator was inserted");
            row.sample_count += 1;
            match status {
                "compatible" => row.compatible_sample_count += 1,
                "partial" => row.partial_sample_count += 1,
                _ => row.missing_sample_count += 1,
            }
            row.samples.push(JsonValue::object([
                ("sample_id", JsonValue::String(sample_id.clone())),
                ("display_name", JsonValue::String(info.display_name.clone())),
                ("group_label", JsonValue::String(info.group_label.clone())),
                ("status", JsonValue::String(status.to_string())),
                (
                    "matched_channels",
                    workflow
                        .get("matched_channels")
                        .cloned()
                        .unwrap_or_else(|| JsonValue::Array(Vec::new())),
                ),
                (
                    "missing_markers",
                    workflow
                        .get("missing_markers")
                        .cloned()
                        .unwrap_or_else(|| JsonValue::Array(Vec::new())),
                ),
            ]));
        }
    }

    JsonValue::Array(
        workflow_order
            .into_iter()
            .filter_map(|workflow_id| {
                let row = readiness.remove(&workflow_id)?;
                let status =
                    if row.sample_count > 0 && row.compatible_sample_count == row.sample_count {
                        "compatible"
                    } else if row.compatible_sample_count + row.partial_sample_count > 0 {
                        "partial"
                    } else {
                        "missing"
                    };
                Some(JsonValue::object([
                    ("id", JsonValue::String(workflow_id)),
                    ("name", JsonValue::String(row.name)),
                    ("status", JsonValue::String(status.to_string())),
                    ("sample_count", JsonValue::Number(row.sample_count as f64)),
                    (
                        "compatible_sample_count",
                        JsonValue::Number(row.compatible_sample_count as f64),
                    ),
                    (
                        "partial_sample_count",
                        JsonValue::Number(row.partial_sample_count as f64),
                    ),
                    (
                        "missing_sample_count",
                        JsonValue::Number(row.missing_sample_count as f64),
                    ),
                    ("samples", JsonValue::Array(row.samples)),
                ]))
            })
            .collect(),
    )
}

fn assay_workflows_json(sample: &SampleFrame) -> JsonValue {
    JsonValue::Array(vec![
        assay_workflow_from_groups(
            "apoptosis-annexin",
            "Apoptosis (Annexin V / 7-AAD)",
            "Evaluate early and late apoptotic fractions with a quadrant-style Annexin V by membrane-integrity dye plot.",
            vec![
                (
                    "Annexin V",
                    find_channels_by_patterns(sample, &["annexin v", "annexinv"]),
                ),
                (
                    "7-AAD or PI",
                    find_channels_by_patterns(
                        sample,
                        &["7-aad", "7aad", "propidium iodide", "pi", "draq7"],
                    ),
                ),
            ],
            vec![
                "Plot Annexin V against 7-AAD/PI after the main cell gate.",
                "Use quadrant gates for viable, early apoptotic, late apoptotic, and necrotic fractions.",
                "Export frequencies for each quadrant across treatment groups.",
            ],
            vec![
                "Annexin V vs 7-AAD/PI scatter",
                "Quadrant frequencies by treatment",
            ],
        ),
        assay_workflow_from_groups(
            "cell-cycle",
            "Cell Cycle / DNA Content",
            "Quantify DNA-content distributions for G0/G1, S, and G2/M style cell-cycle review.",
            vec![(
                "DNA dye",
                find_channels_by_patterns(
                    sample,
                    &[
                        "pi",
                        "propidium iodide",
                        "dapi",
                        "7-aad",
                        "7aad",
                        "hoechst",
                        "draq5",
                        "dna",
                    ],
                ),
            )],
            vec![
                "Start with singlet and debris-exclusion gates.",
                "Review the DNA dye as a histogram before fitting phase gates.",
                "Batch-export count and frequency statistics for each phase gate.",
            ],
            vec!["DNA-content histogram", "Phase gate frequencies"],
        ),
        assay_workflow_from_groups(
            "dna-damage-h2ax",
            "DNA Damage (gamma-H2AX)",
            "Track DNA-damage response by gamma-H2AX positivity or median signal intensity.",
            vec![(
                "gamma-H2AX",
                find_channels_by_patterns(sample, &["gamma h2ax", "gammah2ax", "ph2ax", "h2ax"]),
            )],
            vec![
                "Gate the relevant cells first, then inspect gamma-H2AX signal.",
                "Use positive fraction for thresholded response or median signal for intensity shifts.",
                "Compare dose, time point, or genotype groups with cohort summaries.",
            ],
            vec![
                "gamma-H2AX histogram",
                "Positive fraction or median intensity",
            ],
        ),
        assay_workflow_from_groups(
            "mitochondrial-potential",
            "Mitochondrial Potential (TMRE/TMRM)",
            "Measure mitochondrial membrane potential shifts from potentiometric dye signal.",
            vec![(
                "TMRE/TMRM",
                find_channels_by_patterns(sample, &["tmre", "tmrm", "mitotracker"]),
            )],
            vec![
                "Gate intact cells before reviewing mitochondrial dye signal.",
                "Use median signal for bioenergetic shifts or positive fraction for responder calls.",
                "Compare control and disease/treatment groups with exported summaries.",
            ],
            vec!["TMRE/TMRM histogram", "Median signal by group"],
        ),
        assay_workflow_from_groups(
            "viral-infection",
            "Viral Infection Rate",
            "Quantify infected-cell fractions from viral nucleocapsid or related antigen staining.",
            vec![(
                "Viral antigen",
                find_channels_by_patterns(
                    sample,
                    &[
                        "nucleocapsid",
                        "n protein",
                        "nprotein",
                        "viral n",
                        "sars cov 2 n",
                    ],
                ),
            )],
            vec![
                "Gate target cells, then threshold viral antigen positivity.",
                "Export positive fractions across infection conditions or time points.",
                "Check compensation and transform settings before comparing batches.",
            ],
            vec!["Viral antigen histogram", "Positive fraction by condition"],
        ),
        immunophenotyping_workflow_json(sample),
        assay_workflow_from_groups(
            "reporter-enrichment",
            "Reporter / Edited-Cell Enrichment",
            "Find fluorescent reporter-positive populations for CRISPR, knock-in, or enrichment workflows.",
            vec![(
                "Reporter channel",
                find_channels_by_patterns(
                    sample,
                    &["gfp", "bfp", "rfp", "yfp", "mcherry", "tdtomato"],
                ),
            )],
            vec![
                "Gate viable/singlet cells before reporter positivity.",
                "Use positive fraction for edit/enrichment rate and median signal for expression shifts.",
                "Apply the same gate template across validation samples.",
            ],
            vec!["Reporter histogram", "Reporter-positive fraction"],
        ),
    ])
}

fn assay_workflow_from_groups(
    id: &str,
    name: &str,
    summary: &str,
    required_groups: Vec<(&str, Vec<String>)>,
    suggested_steps: Vec<&str>,
    recommended_outputs: Vec<&str>,
) -> JsonValue {
    let matched_channels = required_groups
        .iter()
        .flat_map(|(_, channels)| channels.iter().cloned())
        .collect::<Vec<_>>();
    let missing_markers = required_groups
        .iter()
        .filter(|(_, channels)| channels.is_empty())
        .map(|(label, _)| (*label).to_string())
        .collect::<Vec<_>>();
    let status = workflow_status(!matched_channels.is_empty(), missing_markers.is_empty());

    assay_workflow_json(
        id,
        name,
        status,
        summary,
        matched_channels,
        missing_markers,
        suggested_steps,
        recommended_outputs,
    )
}

fn immunophenotyping_workflow_json(sample: &SampleFrame) -> JsonValue {
    let matched_channels = find_channels_by_patterns(
        sample,
        &[
            "cd3", "cd4", "cd8", "cd19", "cd14", "cd16", "cd45", "cd56", "cd11b", "f4/80", "f480",
            "ly6g", "ly6c",
        ],
    );
    let missing_markers = if matched_channels.len() >= 2 {
        Vec::new()
    } else {
        vec!["At least two lineage or phenotype markers".to_string()]
    };
    let status = workflow_status(!matched_channels.is_empty(), missing_markers.is_empty());

    assay_workflow_json(
        "immunophenotyping",
        "Immunophenotyping",
        status,
        "Gate immune-cell populations and compare marker expression or population frequencies across samples.",
        matched_channels,
        missing_markers,
        vec![
            "Begin with FSC/SSC and singlet cleanup gates.",
            "Build marker gates from broad lineage markers into focused subsets.",
            "Use batch comparison and cohort summaries for treatment, tissue, or genotype groups.",
        ],
        vec![
            "Marker scatter plots",
            "Population frequencies",
            "Median marker intensity",
        ],
    )
}

fn assay_workflow_json(
    id: &str,
    name: &str,
    status: &str,
    summary: &str,
    matched_channels: Vec<String>,
    missing_markers: Vec<String>,
    suggested_steps: Vec<&str>,
    recommended_outputs: Vec<&str>,
) -> JsonValue {
    JsonValue::object([
        ("id", JsonValue::String(id.to_string())),
        ("name", JsonValue::String(name.to_string())),
        ("status", JsonValue::String(status.to_string())),
        ("summary", JsonValue::String(summary.to_string())),
        ("matched_channels", string_values_json(matched_channels)),
        ("missing_markers", string_values_json(missing_markers)),
        (
            "suggested_steps",
            string_values_json(suggested_steps.into_iter().map(str::to_string).collect()),
        ),
        (
            "recommended_outputs",
            string_values_json(
                recommended_outputs
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
            ),
        ),
    ])
}

fn workflow_status(has_any_match: bool, has_all_required: bool) -> &'static str {
    if has_all_required {
        "compatible"
    } else if has_any_match {
        "partial"
    } else {
        "missing"
    }
}

fn find_channels_by_patterns(sample: &SampleFrame, patterns: &[&str]) -> Vec<String> {
    let mut matches = Vec::new();
    for channel in sample.channels() {
        if patterns
            .iter()
            .any(|pattern| channel_matches_pattern(channel, pattern))
            && !matches.iter().any(|matched| matched == channel)
        {
            matches.push(channel.clone());
        }
    }
    matches
}

fn channel_matches_pattern(channel: &str, pattern: &str) -> bool {
    let pattern = normalize_marker(pattern);
    if pattern.is_empty() {
        return false;
    }
    let compact = normalize_marker(channel);
    if pattern.starts_with("cd") && pattern[2..].chars().all(|ch| ch.is_ascii_digit()) {
        if compact == pattern {
            return true;
        }
        if compact.starts_with(&pattern) {
            return compact
                .chars()
                .nth(pattern.len())
                .is_some_and(|next| !next.is_ascii_digit());
        }
        return marker_tokens(channel).iter().any(|token| token == &pattern);
    }

    compact.contains(&pattern)
}

fn normalize_marker(value: &str) -> String {
    let mut output = String::new();
    for ch in value.chars() {
        match ch {
            '\u{03b3}' | '\u{0393}' => output.push_str("gamma"),
            _ if ch.is_ascii_alphanumeric() => output.push(ch.to_ascii_lowercase()),
            _ => {}
        }
    }
    output
}

fn marker_tokens(value: &str) -> Vec<String> {
    value
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .map(normalize_marker)
        .filter(|token| !token.is_empty())
        .collect()
}

fn compensation_qc_json(
    sample: &SampleFrame,
    compensation: Option<&CompensationMatrix>,
    analysis_profile: &SampleAnalysisProfile,
    compensation_override_active: bool,
) -> JsonValue {
    let Some(matrix) = compensation else {
        return JsonValue::object([
            ("available", JsonValue::Bool(false)),
            (
                "override_active",
                JsonValue::Bool(compensation_override_active),
            ),
            (
                "enabled",
                JsonValue::Bool(analysis_profile.compensation_enabled),
            ),
            ("status", JsonValue::String("not_available".to_string())),
            (
                "message",
                JsonValue::String(
                    "No parsed compensation matrix was found in this sample.".to_string(),
                ),
            ),
            ("source_key", JsonValue::Null),
            ("source_kind", JsonValue::String("none".to_string())),
            ("dimension", JsonValue::Number(0.0)),
            ("parameter_count", JsonValue::Number(0.0)),
            ("value_count", JsonValue::Number(0.0)),
            ("expected_value_count", JsonValue::Number(0.0)),
            ("finite_values", JsonValue::Bool(true)),
            ("channels", JsonValue::Array(Vec::new())),
            ("matched_channels", JsonValue::Array(Vec::new())),
            ("missing_channels", JsonValue::Array(Vec::new())),
            ("duplicate_channels", JsonValue::Array(Vec::new())),
            ("diagonal_min", JsonValue::Null),
            ("diagonal_max", JsonValue::Null),
            ("off_diagonal_abs_max", JsonValue::Null),
            (
                "warnings",
                string_values_json(vec![
                    "Compensation is unavailable for this sample.".to_string(),
                ]),
            ),
        ]);
    };

    let expected_value_count = matrix.dimension.saturating_mul(matrix.dimension);
    let finite_values = matrix.values.iter().all(|value| value.is_finite());
    let mut warnings = Vec::new();
    if matrix.dimension == 0 {
        warnings.push("Compensation matrix dimension is zero.".to_string());
    }
    if matrix.parameter_names.len() != matrix.dimension {
        warnings.push(format!(
            "Matrix dimension is {} but {} parameter names were parsed.",
            matrix.dimension,
            matrix.parameter_names.len()
        ));
    }
    if matrix.values.len() != expected_value_count {
        warnings.push(format!(
            "Matrix dimension expects {expected_value_count} values but {} were parsed.",
            matrix.values.len()
        ));
    }
    if !finite_values {
        warnings.push("Matrix contains non-finite spillover values.".to_string());
    }

    let mut seen_channels = Vec::<String>::new();
    let mut duplicate_channels = Vec::<String>::new();
    for channel in &matrix.parameter_names {
        if seen_channels.iter().any(|seen| seen == channel) {
            if !duplicate_channels.iter().any(|seen| seen == channel) {
                duplicate_channels.push(channel.clone());
            }
        } else {
            seen_channels.push(channel.clone());
        }
    }
    if !duplicate_channels.is_empty() {
        warnings.push(format!(
            "Matrix repeats compensation channel(s): {}.",
            duplicate_channels.join(", ")
        ));
    }

    let mut matched_channels = Vec::new();
    let mut missing_channels = Vec::new();
    for channel in &matrix.parameter_names {
        if sample.channel_index(channel).is_some() {
            matched_channels.push(channel.clone());
        } else {
            missing_channels.push(channel.clone());
        }
    }
    if !missing_channels.is_empty() {
        warnings.push(format!(
            "Matrix references channel(s) not found in this sample: {}.",
            missing_channels.join(", ")
        ));
    }

    let (diagonal_min, diagonal_max, off_diagonal_abs_max) =
        compensation_matrix_summary_values(matrix);
    let status = if warnings.is_empty() {
        if analysis_profile.compensation_enabled {
            "ready"
        } else {
            "available"
        }
    } else {
        "warning"
    };
    let source_label = if compensation_override_active {
        "Compensation override"
    } else {
        "Compensation matrix"
    };
    let message = match status {
        "ready" => format!("{source_label} is parsed, compatible, and currently applied."),
        "available" => {
            format!("{source_label} is parsed and compatible, but is not currently applied.")
        }
        _ => format!(
            "Review {source_label} warnings before using this sample for compensated analysis."
        ),
    };

    JsonValue::object([
        ("available", JsonValue::Bool(true)),
        (
            "override_active",
            JsonValue::Bool(compensation_override_active),
        ),
        (
            "enabled",
            JsonValue::Bool(analysis_profile.compensation_enabled),
        ),
        ("status", JsonValue::String(status.to_string())),
        ("message", JsonValue::String(message)),
        ("source_key", JsonValue::String(matrix.source_key.clone())),
        (
            "source_kind",
            JsonValue::String(if compensation_override_active {
                "override".to_string()
            } else {
                "parsed".to_string()
            }),
        ),
        ("dimension", JsonValue::Number(matrix.dimension as f64)),
        (
            "parameter_count",
            JsonValue::Number(matrix.parameter_names.len() as f64),
        ),
        ("value_count", JsonValue::Number(matrix.values.len() as f64)),
        (
            "expected_value_count",
            JsonValue::Number(expected_value_count as f64),
        ),
        ("finite_values", JsonValue::Bool(finite_values)),
        (
            "channels",
            string_values_json(matrix.parameter_names.clone()),
        ),
        ("matched_channels", string_values_json(matched_channels)),
        ("missing_channels", string_values_json(missing_channels)),
        ("duplicate_channels", string_values_json(duplicate_channels)),
        ("diagonal_min", optional_number_json(diagonal_min)),
        ("diagonal_max", optional_number_json(diagonal_max)),
        (
            "off_diagonal_abs_max",
            optional_number_json(off_diagonal_abs_max),
        ),
        ("warnings", string_values_json(warnings)),
    ])
}

fn compensation_matrix_summary_values(
    matrix: &CompensationMatrix,
) -> (Option<f64>, Option<f64>, Option<f64>) {
    if matrix.dimension == 0 || matrix.values.len() < matrix.dimension * matrix.dimension {
        return (None, None, None);
    }

    let mut diagonal_min = f64::INFINITY;
    let mut diagonal_max = f64::NEG_INFINITY;
    let mut off_diagonal_abs_max = 0.0f64;
    let mut saw_diagonal = false;
    let mut saw_off_diagonal = false;
    for row in 0..matrix.dimension {
        for column in 0..matrix.dimension {
            let value = matrix.values[(row * matrix.dimension) + column];
            if !value.is_finite() {
                continue;
            }
            if row == column {
                diagonal_min = diagonal_min.min(value);
                diagonal_max = diagonal_max.max(value);
                saw_diagonal = true;
            } else {
                off_diagonal_abs_max = off_diagonal_abs_max.max(value.abs());
                saw_off_diagonal = true;
            }
        }
    }

    (
        saw_diagonal.then_some(diagonal_min),
        saw_diagonal.then_some(diagonal_max),
        saw_off_diagonal.then_some(off_diagonal_abs_max),
    )
}

fn string_values_json(values: Vec<String>) -> JsonValue {
    JsonValue::Array(values.into_iter().map(JsonValue::String).collect())
}

fn workspace_sample_json(
    sample_id: &str,
    sample_info: &DesktopSampleInfo,
    source_override: Option<&WorkspaceSampleSource>,
    sample: &SampleFrame,
    compensation: Option<&CompensationMatrix>,
    acquisition: &FcsAcquisitionMetadata,
    source_byte_integrity: Option<&SourceByteIntegrity>,
) -> JsonValue {
    let default_source = match &sample_info.source_path {
        Some(path) => WorkspaceSampleSource::FcsFile(path.clone()),
        None => WorkspaceSampleSource::EmbeddedDemo,
    };
    let source = source_override.unwrap_or(&default_source);

    JsonValue::object([
        ("id", JsonValue::String(sample_id.to_string())),
        (
            "display_name",
            JsonValue::String(sample_info.display_name.clone()),
        ),
        (
            "group_label",
            JsonValue::String(sample_info.group_label.clone()),
        ),
        ("metadata", sample_info.metadata.to_json_value()),
        (
            "source_kind",
            JsonValue::String(source.kind_name().to_string()),
        ),
        (
            "source_path",
            match source.path() {
                Some(path) => JsonValue::String(path.to_string()),
                None => JsonValue::Null,
            },
        ),
        (
            "source_data_set_index",
            JsonValue::Number(sample_info.source_data_set_index as f64),
        ),
        (
            "integrity",
            workspace_sample_integrity_json(
                sample,
                compensation,
                acquisition,
                source_byte_integrity,
            ),
        ),
    ])
}

fn workspace_sample_integrity_json(
    sample: &SampleFrame,
    compensation: Option<&CompensationMatrix>,
    acquisition: &FcsAcquisitionMetadata,
    source_byte_integrity: Option<&SourceByteIntegrity>,
) -> JsonValue {
    let mut values = BTreeMap::new();
    values.insert(
        "sample_fingerprint".to_string(),
        JsonValue::String(format!("{:016x}", sample.fingerprint())),
    );
    values.insert(
        "compensation_hash".to_string(),
        JsonValue::String(format!("{:016x}", compensation_matrix_hash(compensation))),
    );
    values.insert(
        "acquisition_hash".to_string(),
        JsonValue::String(format!("{:016x}", acquisition_metadata_hash(acquisition))),
    );
    if let Some(source_byte_integrity) = source_byte_integrity {
        values.insert(
            "source_byte_count".to_string(),
            JsonValue::Number(source_byte_integrity.byte_count as f64),
        );
        values.insert(
            "source_stable_hash".to_string(),
            JsonValue::String(format!("{:016x}", source_byte_integrity.stable_hash)),
        );
    }
    JsonValue::Object(values)
}

fn source_byte_integrity_for_bytes(bytes: &[u8]) -> SourceByteIntegrity {
    let mut hasher = StableHasher::new();
    hasher.update(bytes);
    SourceByteIntegrity {
        byte_count: bytes.len() as u64,
        stable_hash: hasher.finish_u64(),
    }
}

fn portable_bundle_source_key(source_path: &Path) -> String {
    fs::canonicalize(source_path)
        .unwrap_or_else(|_| source_path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

fn portable_bundle_source_file_name(index: usize, source_path: &Path) -> String {
    let stem = source_path
        .file_stem()
        .and_then(|value| value.to_str())
        .map(sanitize_path_component)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "sample".to_string());
    let extension = source_path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("fcs");
    format!("{:03}-{stem}.{extension}", index + 1)
}

fn sanitize_path_component(value: &str) -> String {
    let mut sanitized = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>();
    while sanitized.contains("--") {
        sanitized = sanitized.replace("--", "-");
    }
    let sanitized = sanitized.trim_matches('-');
    if sanitized.is_empty() {
        "sample".to_string()
    } else {
        sanitized.to_string()
    }
}

fn samples_json(
    environment: &ReplayEnvironment,
    sample_order: &[String],
    sample_info: &BTreeMap<String, DesktopSampleInfo>,
) -> JsonValue {
    JsonValue::Array(
        sample_order
            .iter()
            .filter_map(|sample_id| {
                let sample = environment.sample(sample_id)?;
                let info = sample_info.get(sample_id)?;
                Some(JsonValue::object([
                    ("id", JsonValue::String(sample_id.clone())),
                    ("display_name", JsonValue::String(info.display_name.clone())),
                    ("group_label", JsonValue::String(info.group_label.clone())),
                    ("metadata", info.metadata.to_json_value()),
                    (
                        "source_path",
                        match &info.source_path {
                            Some(path) => JsonValue::String(path.clone()),
                            None => JsonValue::Null,
                        },
                    ),
                    (
                        "source_data_set_index",
                        JsonValue::Number(info.source_data_set_index as f64),
                    ),
                    (
                        "event_count",
                        JsonValue::Number(sample.event_count() as f64),
                    ),
                    (
                        "channel_count",
                        JsonValue::Number(sample.channels().len() as f64),
                    ),
                ]))
            })
            .collect(),
    )
}

fn load_sample_artifact_from_source(
    source: &WorkspaceSampleSource,
    source_data_set_index: usize,
    sample_id: &str,
    integrity: Option<&WorkspaceSampleIntegrity>,
) -> Result<DesktopSampleArtifact, String> {
    match source {
        WorkspaceSampleSource::EmbeddedDemo => {
            if source_data_set_index != 0 {
                return Err(format!(
                    "workspace sample '{sample_id}' declares source data set #{} for embedded demo data",
                    source_data_set_index + 1
                ));
            }
            let artifact = DesktopSampleArtifact {
                raw_sample: demo_sample(sample_id.to_string())?,
                compensation: None,
                acquisition: FcsAcquisitionMetadata::default(),
                default_transforms: BTreeMap::new(),
            };
            validate_workspace_sample_integrity(sample_id, integrity, None, &artifact)?;
            Ok(artifact)
        }
        WorkspaceSampleSource::FcsFile(path) => {
            let bytes = fs::read(path)
                .map_err(|error| format!("failed to read FCS file '{}': {error}", path))?;
            let byte_integrity = source_byte_integrity_for_bytes(&bytes);
            let parsed = parse_fcs_data_set_for_workspace(path, &bytes, source_data_set_index)?;
            let compensation = parsed.compensation.clone();
            let acquisition = parsed.acquisition.clone();
            let fcs_channels = parsed.channels.clone();
            let data_type = parsed.data_type;
            let raw_sample = parsed
                .into_sample_frame(sample_id.to_string())
                .map_err(|error| format!("failed to convert FCS file '{}': {error}", path))?;
            let artifact = DesktopSampleArtifact {
                default_transforms: default_display_transforms(
                    &fcs_channels,
                    data_type,
                    raw_sample.channels(),
                ),
                raw_sample,
                compensation,
                acquisition,
            };
            validate_workspace_sample_integrity(
                sample_id,
                integrity,
                Some(&byte_integrity),
                &artifact,
            )?;
            Ok(artifact)
        }
    }
}

fn parse_fcs_data_set_for_workspace(
    path: &str,
    bytes: &[u8],
    source_data_set_index: usize,
) -> Result<FcsFile, String> {
    if source_data_set_index == 0 {
        return parse_fcs(bytes)
            .map_err(|error| format!("failed to parse FCS file '{}': {error}", path));
    }

    let data_sets = parse_fcs_data_sets(bytes)
        .map_err(|error| format!("failed to parse FCS data sets in '{}': {error}", path))?;
    data_sets
        .into_iter()
        .nth(source_data_set_index)
        .ok_or_else(|| {
            format!(
                "FCS file '{}' does not contain data set #{}",
                path,
                source_data_set_index + 1
            )
        })
}

fn validate_workspace_sample_integrity(
    sample_id: &str,
    integrity: Option<&WorkspaceSampleIntegrity>,
    source_byte_integrity: Option<&SourceByteIntegrity>,
    artifact: &DesktopSampleArtifact,
) -> Result<(), String> {
    let Some(integrity) = integrity else {
        return Ok(());
    };

    if let Some(expected_byte_count) = integrity.source_byte_count {
        let actual_byte_count = source_byte_integrity
            .map(|value| value.byte_count)
            .ok_or_else(|| {
                format!(
                    "workspace sample '{sample_id}' declares source byte integrity but has no source file"
                )
            })?;
        if actual_byte_count != expected_byte_count {
            return Err(format!(
                "workspace sample '{sample_id}' source byte count changed: expected {expected_byte_count}, found {actual_byte_count}"
            ));
        }
    }
    if let Some(expected_hash) = integrity.source_stable_hash {
        let actual_hash = source_byte_integrity
            .map(|value| value.stable_hash)
            .ok_or_else(|| {
                format!(
                    "workspace sample '{sample_id}' declares source hash integrity but has no source file"
                )
            })?;
        if actual_hash != expected_hash {
            return Err(format!(
                "workspace sample '{sample_id}' source hash changed: expected {expected_hash:016x}, found {actual_hash:016x}"
            ));
        }
    }

    let actual_fingerprint = artifact.raw_sample.fingerprint();
    if actual_fingerprint != integrity.sample_fingerprint {
        // When the source bytes are verified unchanged, a fingerprint change
        // means the parser now decodes the same file differently (for example
        // log-amplified $PnE channels are now converted to linear values).
        // Gates saved against the old values would select different events,
        // so refuse to load rather than silently reinterpret them.
        let parser_changed_hint = if integrity.source_stable_hash.is_some() {
            "; the source file is unchanged, so this workspace was saved by an older \
             Parallax version that decoded this file differently (e.g. before $PnE \
             log-amplified channels were linearized). Re-import the sample and redraw \
             its gates"
        } else {
            ""
        };
        return Err(format!(
            "workspace sample '{sample_id}' parsed fingerprint changed: expected {:016x}, found {:016x}{parser_changed_hint}",
            integrity.sample_fingerprint, actual_fingerprint
        ));
    }

    let actual_compensation_hash = compensation_matrix_hash(artifact.compensation.as_ref());
    if actual_compensation_hash != integrity.compensation_hash {
        return Err(format!(
            "workspace sample '{sample_id}' compensation hash changed: expected {:016x}, found {:016x}",
            integrity.compensation_hash, actual_compensation_hash
        ));
    }

    if let Some(expected_acquisition_hash) = integrity.acquisition_hash {
        let actual_acquisition_hash = acquisition_metadata_hash(&artifact.acquisition);
        if actual_acquisition_hash != expected_acquisition_hash {
            return Err(format!(
                "workspace sample '{sample_id}' acquisition metadata hash changed: expected {expected_acquisition_hash:016x}, found {actual_acquisition_hash:016x}"
            ));
        }
    }

    Ok(())
}

fn commands_json(log: &CommandLog) -> JsonValue {
    JsonValue::Array(
        log.records()
            .iter()
            .map(|record| {
                JsonValue::object([
                    ("sequence", JsonValue::Number(record.sequence as f64)),
                    ("kind", JsonValue::String(record.command.kind().to_string())),
                    (
                        "sample_id",
                        JsonValue::String(record.command.sample_id().to_string()),
                    ),
                    (
                        "population_id",
                        JsonValue::String(record.command.population_id().to_string()),
                    ),
                    (
                        "parent_population",
                        match record.command.parent_population() {
                            Some(parent) => JsonValue::String(parent.to_string()),
                            None => JsonValue::Null,
                        },
                    ),
                ])
            })
            .collect(),
    )
}

fn population_stats_csv(
    stats: &[PopulationStats],
    sample_info: &BTreeMap<String, DesktopSampleInfo>,
) -> String {
    let mut output = String::from("sample_id,display_name,group_label,");
    output.push_str(&metadata_csv_header());
    output.push_str(",population_key,population_id,parent_population,matched_events,parent_events,frequency_of_all,frequency_of_parent,channel,mean,median,geometric_mean,p5,p95,cv\n");
    let empty_metadata = SampleMetadata::default();
    for population in stats {
        let info = sample_info.get(&population.sample_id);
        let display_name = info
            .map(|info| info.display_name.as_str())
            .unwrap_or(&population.sample_id);
        let group_label = info
            .map(|info| info.group_label.as_str())
            .unwrap_or("Ungrouped");
        let metadata = info.map(|info| &info.metadata).unwrap_or(&empty_metadata);
        let key = stats_key(&population.population_id);
        let parent_population = population.parent_population.as_deref().unwrap_or("");
        for channel in &population.channel_stats {
            let _ = writeln!(
                output,
                "{},{},{},{},{},{},{},{},{},{:.6},{:.6},{},{},{},{},{},{},{}",
                csv_field(&population.sample_id),
                csv_field(display_name),
                csv_field(group_label),
                metadata_csv_fields(metadata),
                csv_field(&key),
                csv_field(&population.population_id),
                csv_field(parent_population),
                population.matched_events,
                population.parent_events,
                population.frequency_of_all,
                population.frequency_of_parent,
                csv_field(&channel.channel),
                csv_number(channel.mean),
                csv_number(channel.median),
                csv_number(channel.geometric_mean),
                csv_number(channel.percentile_5),
                csv_number(channel.percentile_95),
                csv_number(channel.cv),
            );
        }
    }
    output
}

fn population_comparison_row_json(row: PopulationComparisonRow) -> JsonValue {
    JsonValue::object([
        ("sample_id", JsonValue::String(row.sample_id)),
        ("display_name", JsonValue::String(row.display_name)),
        ("group_label", JsonValue::String(row.group_label)),
        ("metadata", row.metadata.to_json_value()),
        (
            "source_path",
            match row.source_path {
                Some(path) => JsonValue::String(path),
                None => JsonValue::Null,
            },
        ),
        ("is_active_sample", JsonValue::Bool(row.is_active_sample)),
        ("status", JsonValue::String(row.status)),
        ("matched_events", optional_usize_json(row.matched_events)),
        ("parent_events", optional_usize_json(row.parent_events)),
        (
            "frequency_of_all",
            optional_number_json(row.frequency_of_all),
        ),
        (
            "frequency_of_parent",
            optional_number_json(row.frequency_of_parent),
        ),
        (
            "delta_frequency_of_all",
            optional_number_json(row.delta_frequency_of_all),
        ),
        (
            "delta_frequency_of_parent",
            optional_number_json(row.delta_frequency_of_parent),
        ),
        (
            "derived_metric_status",
            JsonValue::String(row.derived_metric_status),
        ),
        (
            "derived_metric_value",
            optional_number_json(row.derived_metric_value),
        ),
        (
            "derived_metric_delta_value",
            optional_number_json(row.derived_metric_delta_value),
        ),
        (
            "derived_metric_message",
            match row.derived_metric_message {
                Some(message) => JsonValue::String(message),
                None => JsonValue::Null,
            },
        ),
    ])
}

fn population_group_summary_row_json(row: PopulationGroupSummaryRow) -> JsonValue {
    JsonValue::object([
        ("group_label", JsonValue::String(row.group_label)),
        ("is_active_group", JsonValue::Bool(row.is_active_group)),
        ("sample_count", JsonValue::Number(row.sample_count as f64)),
        (
            "available_sample_count",
            JsonValue::Number(row.available_sample_count as f64),
        ),
        (
            "missing_sample_count",
            JsonValue::Number(row.missing_sample_count as f64),
        ),
        (
            "derived_metric_available_sample_count",
            JsonValue::Number(row.derived_metric_available_sample_count as f64),
        ),
        (
            "derived_metric_unavailable_sample_count",
            JsonValue::Number(row.derived_metric_unavailable_sample_count as f64),
        ),
        (
            "total_matched_events",
            JsonValue::Number(row.total_matched_events as f64),
        ),
        (
            "total_parent_events",
            JsonValue::Number(row.total_parent_events as f64),
        ),
        (
            "mean_frequency_of_all",
            optional_number_json(row.mean_frequency_of_all),
        ),
        (
            "mean_frequency_of_parent",
            optional_number_json(row.mean_frequency_of_parent),
        ),
        (
            "delta_mean_frequency_of_all",
            optional_number_json(row.delta_mean_frequency_of_all),
        ),
        (
            "delta_mean_frequency_of_parent",
            optional_number_json(row.delta_mean_frequency_of_parent),
        ),
        (
            "mean_derived_metric_value",
            optional_number_json(row.mean_derived_metric_value),
        ),
        (
            "delta_mean_derived_metric_value",
            optional_number_json(row.delta_mean_derived_metric_value),
        ),
    ])
}

fn population_comparison_csv(
    population_key: &str,
    population_id: &str,
    active_sample_id: &str,
    active_group_label: &str,
    rows: &[PopulationComparisonRow],
) -> String {
    let mut output = String::from(
        "population_key,population_id,active_sample_id,active_group_label,sample_id,display_name,group_label,",
    );
    output.push_str(&metadata_csv_header());
    output.push_str(",source_path,status,is_active_sample,matched_events,parent_events,frequency_of_all,frequency_of_parent,delta_frequency_of_all,delta_frequency_of_parent\n");
    for row in rows {
        let _ = writeln!(
            output,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_field(population_key),
            csv_field(population_id),
            csv_field(active_sample_id),
            csv_field(active_group_label),
            csv_field(&row.sample_id),
            csv_field(&row.display_name),
            csv_field(&row.group_label),
            metadata_csv_fields(&row.metadata),
            csv_field(row.source_path.as_deref().unwrap_or("")),
            csv_field(&row.status),
            row.is_active_sample,
            csv_optional_usize(row.matched_events),
            csv_optional_usize(row.parent_events),
            csv_number(row.frequency_of_all),
            csv_number(row.frequency_of_parent),
            csv_number(row.delta_frequency_of_all),
            csv_number(row.delta_frequency_of_parent),
        );
    }
    output
}

fn population_group_summary_csv(
    population_key: &str,
    population_id: &str,
    active_sample_id: &str,
    active_group_label: &str,
    rows: &[PopulationGroupSummaryRow],
) -> String {
    let mut output = String::from(
        "population_key,population_id,active_sample_id,active_group_label,group_label,is_active_group,sample_count,available_sample_count,missing_sample_count,derived_metric_available_sample_count,derived_metric_unavailable_sample_count,total_matched_events,total_parent_events,mean_frequency_of_all,mean_frequency_of_parent,delta_mean_frequency_of_all,delta_mean_frequency_of_parent,mean_derived_metric_value,delta_mean_derived_metric_value\n",
    );
    for row in rows {
        let _ = writeln!(
            output,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_field(population_key),
            csv_field(population_id),
            csv_field(active_sample_id),
            csv_field(active_group_label),
            csv_field(&row.group_label),
            row.is_active_group,
            row.sample_count,
            row.available_sample_count,
            row.missing_sample_count,
            row.derived_metric_available_sample_count,
            row.derived_metric_unavailable_sample_count,
            row.total_matched_events,
            row.total_parent_events,
            csv_number(row.mean_frequency_of_all),
            csv_number(row.mean_frequency_of_parent),
            csv_number(row.delta_mean_frequency_of_all),
            csv_number(row.delta_mean_frequency_of_parent),
            csv_number(row.mean_derived_metric_value),
            csv_number(row.delta_mean_derived_metric_value),
        );
    }
    output
}

fn remap_command_log_to_sample(source_log: &CommandLog, target_sample_id: &str) -> CommandLog {
    let mut next_log = CommandLog::new();
    for record in source_log.records() {
        next_log.append(record.command.with_sample_id(target_sample_id.to_string()));
    }
    next_log
}

fn gate_template_document_json(
    source_sample_id: &str,
    source_info: &DesktopSampleInfo,
    command_log: &CommandLog,
) -> Result<JsonValue, String> {
    Ok(JsonValue::object([
        (
            "kind",
            JsonValue::String("parallax_gate_template".to_string()),
        ),
        ("version", JsonValue::Number(1.0)),
        (
            "source_sample_id",
            JsonValue::String(source_sample_id.to_string()),
        ),
        (
            "source_display_name",
            JsonValue::String(source_info.display_name.clone()),
        ),
        (
            "source_group_label",
            JsonValue::String(source_info.group_label.clone()),
        ),
        ("source_metadata", source_info.metadata.to_json_value()),
        (
            "command_count",
            JsonValue::Number(command_log.records().len() as f64),
        ),
        (
            "command_log_hash",
            JsonValue::String(format!("{:016x}", command_log.execution_hash())),
        ),
        (
            "command_log",
            JsonValue::parse(&command_log.to_json()).map_err(|error| error.to_string())?,
        ),
    ]))
}

fn parse_gate_template_command_log(input: &str) -> Result<CommandLog, String> {
    let parsed = JsonValue::parse(input).map_err(|error| error.to_string())?;
    let kind = parsed
        .get("kind")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "gate template is missing kind".to_string())?;
    if kind != "parallax_gate_template" {
        return Err(format!("unsupported gate template kind '{kind}'"));
    }
    let version = parsed
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| "gate template is missing version".to_string())?;
    if version != 1 {
        return Err(format!("unsupported gate template version '{version}'"));
    }
    let command_log_value = parsed
        .get("command_log")
        .ok_or_else(|| "gate template is missing command_log".to_string())?;
    CommandLog::from_json(&command_log_value.stringify_canonical())
        .map_err(|error| format!("invalid gate template command_log: {error}"))
}

fn population_derived_metric_csv(
    population_key: &str,
    population_id: &str,
    active_sample_id: &str,
    metric: &DerivedMetricDefinition,
    rows: &[PopulationComparisonRow],
) -> String {
    let mut output = String::from(
        "population_key,population_id,active_sample_id,metric_kind,metric_label,sample_id,display_name,group_label,",
    );
    output.push_str(&metadata_csv_header());
    output.push_str(",status,is_active_sample,value,delta_value,message\n");
    for row in rows {
        let _ = writeln!(
            output,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            csv_field(population_key),
            csv_field(population_id),
            csv_field(active_sample_id),
            csv_field(metric.kind_name()),
            csv_field(&metric.label()),
            csv_field(&row.sample_id),
            csv_field(&row.display_name),
            csv_field(&row.group_label),
            metadata_csv_fields(&row.metadata),
            csv_field(&row.derived_metric_status),
            row.is_active_sample,
            csv_number(row.derived_metric_value),
            csv_number(row.derived_metric_delta_value),
            csv_field(row.derived_metric_message.as_deref().unwrap_or("")),
        );
    }
    output
}

fn metadata_csv_header() -> String {
    SampleMetadata::FIELDS.join(",")
}

fn metadata_csv_fields(metadata: &SampleMetadata) -> String {
    metadata
        .csv_values()
        .into_iter()
        .map(csv_field)
        .collect::<Vec<_>>()
        .join(",")
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

fn csv_number(value: Option<f64>) -> String {
    value.map(|value| format!("{value:.6}")).unwrap_or_default()
}

fn csv_optional_usize(value: Option<usize>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn optional_number_json(value: Option<f64>) -> JsonValue {
    match value {
        Some(value) if value.is_finite() => JsonValue::Number(value),
        None => JsonValue::Null,
        _ => JsonValue::Null,
    }
}

fn optional_usize_json(value: Option<usize>) -> JsonValue {
    match value {
        Some(value) => JsonValue::Number(value as f64),
        None => JsonValue::Null,
    }
}

fn default_group_label() -> String {
    "Ungrouped".to_string()
}

fn normalize_group_label(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        default_group_label()
    } else {
        trimmed.to_string()
    }
}

fn normalize_metadata_text(value: &str) -> String {
    value.trim().to_string()
}

fn stats_key(population_id: &str) -> String {
    if population_id == "All Events" {
        "__all__".to_string()
    } else {
        population_id.to_string()
    }
}

fn find_population_stats_for_key(
    sample: &SampleFrame,
    state: &WorkspaceState,
    population_key: &str,
) -> Result<Option<PopulationStats>, String> {
    let stats = compute_population_stats_table(sample, state).map_err(|error| error.to_string())?;
    Ok(stats
        .into_iter()
        .find(|entry| stats_key(&entry.population_id) == population_key))
}

fn population_group_summaries(
    rows: &[PopulationComparisonRow],
    active_group_label: &str,
) -> Vec<PopulationGroupSummaryRow> {
    let mut grouped = BTreeMap::<String, Vec<&PopulationComparisonRow>>::new();
    for row in rows {
        grouped
            .entry(row.group_label.clone())
            .or_default()
            .push(row);
    }

    let mut summaries = grouped
        .into_iter()
        .map(|(group_label, rows)| {
            let sample_count = rows.len();
            let available_rows = rows
                .iter()
                .filter(|row| row.status == "available")
                .copied()
                .collect::<Vec<_>>();
            let metric_available_rows = available_rows
                .iter()
                .filter(|row| row.derived_metric_value.is_some())
                .copied()
                .collect::<Vec<_>>();
            let available_sample_count = available_rows.len();
            let missing_sample_count = sample_count.saturating_sub(available_sample_count);
            let derived_metric_available_sample_count = metric_available_rows.len();
            let derived_metric_unavailable_sample_count =
                available_sample_count.saturating_sub(derived_metric_available_sample_count);
            let total_matched_events = available_rows
                .iter()
                .filter_map(|row| row.matched_events)
                .sum::<usize>();
            let total_parent_events = available_rows
                .iter()
                .filter_map(|row| row.parent_events)
                .sum::<usize>();
            let mean_frequency_of_all = average_option(
                &available_rows
                    .iter()
                    .filter_map(|row| row.frequency_of_all)
                    .collect::<Vec<_>>(),
            );
            let mean_frequency_of_parent = average_option(
                &available_rows
                    .iter()
                    .filter_map(|row| row.frequency_of_parent)
                    .collect::<Vec<_>>(),
            );
            let mean_derived_metric_value = average_option(
                &metric_available_rows
                    .iter()
                    .filter_map(|row| row.derived_metric_value)
                    .collect::<Vec<_>>(),
            );

            PopulationGroupSummaryRow {
                is_active_group: group_label == active_group_label,
                group_label,
                sample_count,
                available_sample_count,
                missing_sample_count,
                derived_metric_available_sample_count,
                derived_metric_unavailable_sample_count,
                total_matched_events,
                total_parent_events,
                mean_frequency_of_all,
                mean_frequency_of_parent,
                delta_mean_frequency_of_all: None,
                delta_mean_frequency_of_parent: None,
                mean_derived_metric_value,
                delta_mean_derived_metric_value: None,
            }
        })
        .collect::<Vec<_>>();

    let active_baseline = summaries
        .iter()
        .find(|row| row.group_label == active_group_label)
        .map(|row| {
            (
                row.mean_frequency_of_all,
                row.mean_frequency_of_parent,
                row.mean_derived_metric_value,
            )
        });

    if let Some((baseline_all, baseline_parent, baseline_metric)) = active_baseline {
        for row in &mut summaries {
            row.delta_mean_frequency_of_all = match (row.mean_frequency_of_all, baseline_all) {
                (Some(value), Some(baseline)) => Some(value - baseline),
                _ => None,
            };
            row.delta_mean_frequency_of_parent =
                match (row.mean_frequency_of_parent, baseline_parent) {
                    (Some(value), Some(baseline)) => Some(value - baseline),
                    _ => None,
                };
            row.delta_mean_derived_metric_value =
                match (row.mean_derived_metric_value, baseline_metric) {
                    (Some(value), Some(baseline)) => Some(value - baseline),
                    _ => None,
                };
        }
    }

    summaries.sort_by(|left, right| {
        right
            .is_active_group
            .cmp(&left.is_active_group)
            .then_with(|| left.group_label.cmp(&right.group_label))
    });
    summaries
}

fn average_option(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f64>() / values.len() as f64)
    }
}

fn default_derived_metric_for_sample(sample: Option<&SampleFrame>) -> DerivedMetricDefinition {
    let channel = sample
        .and_then(default_metric_channel_for_sample)
        .unwrap_or_else(|| "FSC-A".to_string());
    DerivedMetricDefinition::PositiveFraction {
        channel,
        threshold: 1.0,
    }
}

fn default_metric_channel_for_sample(sample: &SampleFrame) -> Option<String> {
    sample
        .channels()
        .iter()
        .find(|channel| !is_time_channel(channel) && !is_structural_channel(channel))
        .cloned()
        .or_else(|| sample.channels().first().cloned())
}

fn validate_derived_metric_for_sample(
    sample: &SampleFrame,
    metric: &DerivedMetricDefinition,
) -> Result<(), String> {
    match metric {
        DerivedMetricDefinition::PositiveFraction { channel, threshold } => {
            if sample.channel_index(channel).is_none() {
                return Err(format!(
                    "derived metric channel '{}' is not present in the active sample",
                    channel
                ));
            }
            if !threshold.is_finite() {
                return Err("derived metric threshold must be finite".to_string());
            }
            Ok(())
        }
        DerivedMetricDefinition::MedianSignal { channel } => {
            if sample.channel_index(channel).is_none() {
                return Err(format!(
                    "derived metric channel '{}' is not present in the active sample",
                    channel
                ));
            }
            Ok(())
        }
        DerivedMetricDefinition::GeometricMeanSignal { channel } => {
            if sample.channel_index(channel).is_none() {
                return Err(format!(
                    "derived metric channel '{}' is not present in the active sample",
                    channel
                ));
            }
            Ok(())
        }
        DerivedMetricDefinition::StainIndex {
            channel,
            negative_population,
        } => {
            if sample.channel_index(channel).is_none() {
                return Err(format!(
                    "derived metric channel '{}' is not present in the active sample",
                    channel
                ));
            }
            if negative_population.trim().is_empty() {
                return Err("derived metric negative population cannot be empty".to_string());
            }
            Ok(())
        }
        DerivedMetricDefinition::MeanRatio {
            numerator_channel,
            denominator_channel,
        } => {
            if sample.channel_index(numerator_channel).is_none() {
                return Err(format!(
                    "derived metric numerator channel '{}' is not present in the active sample",
                    numerator_channel
                ));
            }
            if sample.channel_index(denominator_channel).is_none() {
                return Err(format!(
                    "derived metric denominator channel '{}' is not present in the active sample",
                    denominator_channel
                ));
            }
            Ok(())
        }
    }
}

fn evaluate_derived_metric(
    sample: &SampleFrame,
    state: &WorkspaceState,
    population_key: &str,
    metric: &DerivedMetricDefinition,
) -> DerivedMetricEvaluation {
    let mask = if population_key == "__all__" {
        None
    } else {
        match state.populations.get(population_key) {
            Some(population) => Some(&population.mask),
            None => {
                return DerivedMetricEvaluation {
                    status: "missing_population".to_string(),
                    value: None,
                    message: Some(
                        "This population is not present in the current gate history for this sample."
                            .to_string(),
                    ),
                };
            }
        }
    };

    match metric {
        DerivedMetricDefinition::PositiveFraction { channel, threshold } => {
            let Some(channel_index) = sample.channel_index(channel) else {
                return DerivedMetricEvaluation {
                    status: "missing_channel".to_string(),
                    value: None,
                    message: Some(format!(
                        "Channel '{}' is not present in this sample.",
                        channel
                    )),
                };
            };

            let mut matched = 0usize;
            let mut positives = 0usize;
            for (event_index, row) in sample.events().iter().enumerate() {
                if mask.is_some_and(|mask| !mask.contains(event_index)) {
                    continue;
                }
                matched += 1;
                if row[channel_index] >= *threshold {
                    positives += 1;
                }
            }

            if matched == 0 {
                DerivedMetricEvaluation {
                    status: "empty_population".to_string(),
                    value: None,
                    message: Some("The selected population has zero matched events.".to_string()),
                }
            } else {
                DerivedMetricEvaluation {
                    status: "available".to_string(),
                    value: Some(positives as f64 / matched as f64),
                    message: None,
                }
            }
        }
        DerivedMetricDefinition::MedianSignal { channel } => {
            let Some(channel_index) = sample.channel_index(channel) else {
                return DerivedMetricEvaluation {
                    status: "missing_channel".to_string(),
                    value: None,
                    message: Some(format!(
                        "Channel '{}' is not present in this sample.",
                        channel
                    )),
                };
            };

            let mut values = sample
                .events()
                .iter()
                .enumerate()
                .filter(|(event_index, _)| mask.is_none_or(|mask| mask.contains(*event_index)))
                .map(|(_, row)| row[channel_index])
                .collect::<Vec<_>>();
            values.sort_by(f64::total_cmp);

            match median_sorted_values(&values) {
                Some(value) => DerivedMetricEvaluation {
                    status: "available".to_string(),
                    value: Some(value),
                    message: None,
                },
                None => DerivedMetricEvaluation {
                    status: "empty_population".to_string(),
                    value: None,
                    message: Some("The selected population has zero matched events.".to_string()),
                },
            }
        }
        DerivedMetricDefinition::GeometricMeanSignal { channel } => {
            let Some(channel_index) = sample.channel_index(channel) else {
                return DerivedMetricEvaluation {
                    status: "missing_channel".to_string(),
                    value: None,
                    message: Some(format!(
                        "Channel '{}' is not present in this sample.",
                        channel
                    )),
                };
            };

            let values = sample
                .events()
                .iter()
                .enumerate()
                .filter(|(event_index, _)| mask.is_none_or(|mask| mask.contains(*event_index)))
                .map(|(_, row)| row[channel_index])
                .collect::<Vec<_>>();

            match geometric_mean_values(&values) {
                Ok(Some(value)) => DerivedMetricEvaluation {
                    status: "available".to_string(),
                    value: Some(value),
                    message: None,
                },
                Ok(None) => DerivedMetricEvaluation {
                    status: "empty_population".to_string(),
                    value: None,
                    message: Some("The selected population has zero matched events.".to_string()),
                },
                Err(message) => DerivedMetricEvaluation {
                    status: "undefined".to_string(),
                    value: None,
                    message: Some(message),
                },
            }
        }
        DerivedMetricDefinition::StainIndex {
            channel,
            negative_population,
        } => {
            let Some(channel_index) = sample.channel_index(channel) else {
                return DerivedMetricEvaluation {
                    status: "missing_channel".to_string(),
                    value: None,
                    message: Some(format!(
                        "Channel '{}' is not present in this sample.",
                        channel
                    )),
                };
            };
            let negative_mask = if negative_population == "__all__" {
                None
            } else {
                match state.populations.get(negative_population) {
                    Some(population) => Some(&population.mask),
                    None => {
                        return DerivedMetricEvaluation {
                            status: "missing_population".to_string(),
                            value: None,
                            message: Some(format!(
                                "Negative/background population '{}' is not present in this sample.",
                                negative_population
                            )),
                        };
                    }
                }
            };

            let mut positive_values = channel_values_for_mask(sample, channel_index, mask);
            let mut negative_values = channel_values_for_mask(sample, channel_index, negative_mask);
            positive_values.sort_by(f64::total_cmp);
            negative_values.sort_by(f64::total_cmp);

            let Some(positive_median) = median_sorted_values(&positive_values) else {
                return DerivedMetricEvaluation {
                    status: "empty_population".to_string(),
                    value: None,
                    message: Some(
                        "The selected positive population has zero matched events.".to_string(),
                    ),
                };
            };
            let Some(negative_median) = median_sorted_values(&negative_values) else {
                return DerivedMetricEvaluation {
                    status: "empty_population".to_string(),
                    value: None,
                    message: Some(
                        "The selected negative/background population has zero matched events."
                            .to_string(),
                    ),
                };
            };
            let Some(negative_std_dev) = population_standard_deviation(&negative_values) else {
                return DerivedMetricEvaluation {
                    status: "undefined".to_string(),
                    value: None,
                    message: Some(
                        "The negative/background population standard deviation is unavailable."
                            .to_string(),
                    ),
                };
            };
            if negative_std_dev <= 1e-12 {
                return DerivedMetricEvaluation {
                    status: "undefined".to_string(),
                    value: None,
                    message: Some(
                        "The negative/background population standard deviation is zero."
                            .to_string(),
                    ),
                };
            }

            let value = (positive_median - negative_median) / (2.0 * negative_std_dev);
            if value.is_finite() {
                DerivedMetricEvaluation {
                    status: "available".to_string(),
                    value: Some(value),
                    message: None,
                }
            } else {
                DerivedMetricEvaluation {
                    status: "undefined".to_string(),
                    value: None,
                    message: Some(
                        "Stain index could not be represented as a finite number.".to_string(),
                    ),
                }
            }
        }
        DerivedMetricDefinition::MeanRatio {
            numerator_channel,
            denominator_channel,
        } => {
            let Some(numerator_index) = sample.channel_index(numerator_channel) else {
                return DerivedMetricEvaluation {
                    status: "missing_channel".to_string(),
                    value: None,
                    message: Some(format!(
                        "Channel '{}' is not present in this sample.",
                        numerator_channel
                    )),
                };
            };
            let Some(denominator_index) = sample.channel_index(denominator_channel) else {
                return DerivedMetricEvaluation {
                    status: "missing_channel".to_string(),
                    value: None,
                    message: Some(format!(
                        "Channel '{}' is not present in this sample.",
                        denominator_channel
                    )),
                };
            };

            let mut matched = 0usize;
            let mut numerator_total = 0.0;
            let mut denominator_total = 0.0;
            for (event_index, row) in sample.events().iter().enumerate() {
                if mask.is_some_and(|mask| !mask.contains(event_index)) {
                    continue;
                }
                matched += 1;
                numerator_total += row[numerator_index];
                denominator_total += row[denominator_index];
            }

            if matched == 0 {
                DerivedMetricEvaluation {
                    status: "empty_population".to_string(),
                    value: None,
                    message: Some("The selected population has zero matched events.".to_string()),
                }
            } else {
                let numerator_mean = numerator_total / matched as f64;
                let denominator_mean = denominator_total / matched as f64;
                if denominator_mean.abs() <= 1e-12 {
                    DerivedMetricEvaluation {
                        status: "undefined".to_string(),
                        value: None,
                        message: Some("The denominator mean is zero for this sample.".to_string()),
                    }
                } else {
                    DerivedMetricEvaluation {
                        status: "available".to_string(),
                        value: Some(numerator_mean / denominator_mean),
                        message: None,
                    }
                }
            }
        }
    }
}

fn channel_values_for_mask(
    sample: &SampleFrame,
    channel_index: usize,
    mask: Option<&BitMask>,
) -> Vec<f64> {
    sample
        .events()
        .iter()
        .enumerate()
        .filter(|(event_index, _)| mask.is_none_or(|mask| mask.contains(*event_index)))
        .map(|(_, row)| row[channel_index])
        .collect()
}

fn median_sorted_values(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }

    if values.len() % 2 == 1 {
        Some(values[values.len() / 2])
    } else {
        let upper = values.len() / 2;
        Some((values[upper - 1] / 2.0) + (values[upper] / 2.0))
    }
}

fn population_standard_deviation(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }

    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let variance = values
        .iter()
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>()
        / values.len() as f64;
    let std_dev = variance.sqrt();
    if std_dev.is_finite() {
        Some(std_dev)
    } else {
        None
    }
}

fn geometric_mean_values(values: &[f64]) -> Result<Option<f64>, String> {
    if values.is_empty() {
        return Ok(None);
    }
    if values.iter().any(|value| *value <= 0.0) {
        return Err(
            "gMFI requires every matched event in the selected channel to be strictly positive."
                .to_string(),
        );
    }

    let divisor = values.len() as f64;
    let mut mean_log = 0.0;
    let mut correction = 0.0;
    for value in values {
        let addend = (value.ln() / divisor) - correction;
        let next = mean_log + addend;
        correction = (next - mean_log) - addend;
        mean_log = next;
    }

    let geometric = mean_log.exp();
    if geometric.is_finite() {
        Ok(Some(geometric))
    } else {
        Err("gMFI could not be represented as a finite number.".to_string())
    }
}

fn analysis_actions_json(log: &AnalysisActionLog) -> JsonValue {
    JsonValue::Array(
        log.records()
            .iter()
            .map(|record| match &record.action {
                AnalysisAction::SetCompensationEnabled { enabled, .. } => JsonValue::object([
                    ("sequence", JsonValue::Number(record.sequence as f64)),
                    ("kind", JsonValue::String(record.action.kind().to_string())),
                    (
                        "summary",
                        JsonValue::String(if *enabled {
                            "Apply FCS compensation".to_string()
                        } else {
                            "Disable FCS compensation".to_string()
                        }),
                    ),
                ]),
                AnalysisAction::SetCompensationOverride { matrix, .. } => JsonValue::object([
                    ("sequence", JsonValue::Number(record.sequence as f64)),
                    ("kind", JsonValue::String(record.action.kind().to_string())),
                    (
                        "summary",
                        JsonValue::String(format!(
                            "Override compensation matrix ({}x{})",
                            matrix.dimension, matrix.dimension
                        )),
                    ),
                ]),
                AnalysisAction::ClearCompensationOverride { .. } => JsonValue::object([
                    ("sequence", JsonValue::Number(record.sequence as f64)),
                    ("kind", JsonValue::String(record.action.kind().to_string())),
                    (
                        "summary",
                        JsonValue::String("Clear compensation override".to_string()),
                    ),
                ]),
                AnalysisAction::SetChannelTransform {
                    channel, transform, ..
                } => JsonValue::object([
                    ("sequence", JsonValue::Number(record.sequence as f64)),
                    ("kind", JsonValue::String(record.action.kind().to_string())),
                    (
                        "summary",
                        JsonValue::String(format!(
                            "{channel} -> {}",
                            transform_display_name(transform)
                        )),
                    ),
                ]),
            })
            .collect(),
    )
}

fn compensation_matrix_json(matrix: &CompensationMatrix) -> JsonValue {
    JsonValue::object([
        ("source_key", JsonValue::String(matrix.source_key.clone())),
        ("dimension", JsonValue::Number(matrix.dimension as f64)),
        (
            "parameter_names",
            string_values_json(matrix.parameter_names.clone()),
        ),
        (
            "values",
            JsonValue::Array(
                matrix
                    .values
                    .iter()
                    .map(|value| JsonValue::Number(*value))
                    .collect(),
            ),
        ),
    ])
}

fn parse_compensation_matrix_json(value: &JsonValue) -> Result<CompensationMatrix, String> {
    let dimension = value
        .get("dimension")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| "compensation matrix is missing dimension".to_string())?
        as usize;
    let source_key = value
        .get("source_key")
        .and_then(JsonValue::as_str)
        .filter(|source| !source.trim().is_empty())
        .unwrap_or("override")
        .to_string();
    let parameter_names = value
        .get("parameter_names")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "compensation matrix is missing parameter_names".to_string())?
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .ok_or_else(|| "compensation matrix contains an empty parameter name".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let values = value
        .get("values")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "compensation matrix is missing values".to_string())?
        .iter()
        .map(|entry| {
            let value = entry
                .as_f64()
                .ok_or_else(|| "compensation matrix contains a non-numeric value".to_string())?;
            if value.is_finite() {
                Ok(value)
            } else {
                Err("compensation matrix contains a non-finite value".to_string())
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    validate_compensation_matrix_parts(&source_key, dimension, parameter_names, values)
}

fn parse_compensation_override_text(raw: &str) -> Result<CompensationMatrix, String> {
    let tokens = raw
        .split(|ch: char| ch == ',' || ch == '\t' || ch == '\n' || ch == '\r')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    if tokens.is_empty() {
        return Err("compensation override is empty".to_string());
    }

    let dimension = tokens[0]
        .parse::<usize>()
        .map_err(|_| "compensation override has an invalid dimension".to_string())?;
    let expected = 1 + dimension + dimension * dimension;
    if tokens.len() != expected {
        return Err(format!(
            "compensation override expected {expected} tokens but found {}",
            tokens.len()
        ));
    }

    let parameter_names = tokens[1..1 + dimension]
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    let values = tokens[1 + dimension..]
        .iter()
        .map(|value| {
            value
                .parse::<f64>()
                .map_err(|_| "compensation override contains an invalid float".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;

    validate_compensation_matrix_parts("override", dimension, parameter_names, values)
}

fn validate_compensation_matrix_parts(
    source_key: &str,
    dimension: usize,
    parameter_names: Vec<String>,
    values: Vec<f64>,
) -> Result<CompensationMatrix, String> {
    if dimension == 0 {
        return Err("compensation matrix dimension must be positive".to_string());
    }
    if parameter_names.len() != dimension {
        return Err(format!(
            "compensation matrix dimension is {dimension} but {} parameter names were provided",
            parameter_names.len()
        ));
    }
    if parameter_names.iter().any(|name| name.trim().is_empty()) {
        return Err("compensation matrix contains an empty parameter name".to_string());
    }
    let expected_value_count = dimension * dimension;
    if values.len() != expected_value_count {
        return Err(format!(
            "compensation matrix expected {expected_value_count} values but found {}",
            values.len()
        ));
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Err("compensation matrix contains a non-finite value".to_string());
    }

    Ok(CompensationMatrix {
        source_key: source_key.to_string(),
        dimension,
        parameter_names,
        values,
    })
}

fn transform_json(transform: &ChannelTransform) -> JsonValue {
    transform.to_json_value()
}

fn parse_transform_json(value: &JsonValue) -> Result<ChannelTransform, String> {
    ChannelTransform::from_json_value(value)
}

fn transform_display_name(transform: &ChannelTransform) -> String {
    match transform {
        ChannelTransform::Linear => "linear".to_string(),
        ChannelTransform::SignedLog10 => "signed_log10".to_string(),
        ChannelTransform::Asinh { cofactor } => format!("asinh({cofactor:.0})"),
        ChannelTransform::Biexponential {
            positive_decades,
            negative_decades,
            ..
        } => format!("biexponential(+{positive_decades:.1}/-{negative_decades:.1})"),
        ChannelTransform::Logicle {
            decades,
            linear_width,
        } => format!("logicle(M={decades:.1},W={linear_width:.1})"),
    }
}

fn required_json_string<'a>(value: &'a JsonValue, field: &str) -> Result<&'a str, String> {
    value
        .get(field)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("missing field '{field}'"))
}

fn required_json_bool(value: &JsonValue, field: &str) -> Result<bool, String> {
    value
        .get(field)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| format!("missing field '{field}'"))
}

fn required_json_number(value: &JsonValue, field: &str) -> Result<f64, String> {
    let number = value
        .get(field)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| format!("missing field '{field}'"))?;
    if !number.is_finite() {
        return Err(format!("field '{field}' must be finite"));
    }
    Ok(number)
}

fn parse_hex_u64(value: &str, field: &str) -> Result<u64, String> {
    u64::from_str_radix(value, 16).map_err(|_| format!("invalid field '{field}'"))
}

fn populations_json(
    sample: &SampleFrame,
    state: &WorkspaceState,
    command_log: &CommandLog,
) -> Result<JsonValue, String> {
    let gate_geometries = effective_gate_geometry_by_population(command_log)?;
    let mut values = Vec::with_capacity(state.populations.len() + 1);
    values.push(JsonValue::object([
        ("key", JsonValue::String("__all__".to_string())),
        ("population_id", JsonValue::String("All Events".to_string())),
        ("parent_population", JsonValue::Null),
        ("gate_kind", JsonValue::Null),
        ("gate_geometry", JsonValue::Null),
        (
            "matched_events",
            JsonValue::Number(sample.event_count() as f64),
        ),
        ("node_hash", JsonValue::Null),
    ]));

    values.extend(state.populations.values().map(|population| {
        JsonValue::object([
            ("key", JsonValue::String(population.population_id.clone())),
            (
                "population_id",
                JsonValue::String(population.population_id.clone()),
            ),
            (
                "parent_population",
                match &population.parent_population {
                    Some(parent) => JsonValue::String(parent.clone()),
                    None => JsonValue::Null,
                },
            ),
            (
                "gate_kind",
                gate_geometries
                    .get(&population.population_id)
                    .and_then(|geometry| geometry.get("kind"))
                    .cloned()
                    .unwrap_or(JsonValue::Null),
            ),
            (
                "gate_geometry",
                gate_geometries
                    .get(&population.population_id)
                    .cloned()
                    .unwrap_or(JsonValue::Null),
            ),
            (
                "matched_events",
                JsonValue::Number(population.matched_events as f64),
            ),
            (
                "node_hash",
                JsonValue::String(format!("{:016x}", population.node_hash)),
            ),
        ])
    }));

    Ok(JsonValue::Array(values))
}

fn effective_gate_geometry_by_population(
    command_log: &CommandLog,
) -> Result<BTreeMap<String, JsonValue>, String> {
    let mut values = BTreeMap::new();
    for effective in command_log
        .effective_commands()
        .map_err(|error| error.to_string())?
    {
        let population_id = effective.command.population_id().to_string();
        values.insert(population_id, gate_geometry_json(&effective.command));
    }
    Ok(values)
}

fn gate_geometry_json(command: &Command) -> JsonValue {
    match command {
        Command::RectangleGate {
            x_channel,
            y_channel,
            x_min,
            x_max,
            y_min,
            y_max,
            ..
        } => JsonValue::object([
            ("kind", JsonValue::String("rectangle".to_string())),
            ("x_channel", JsonValue::String(x_channel.clone())),
            ("y_channel", JsonValue::String(y_channel.clone())),
            ("x_min", JsonValue::Number(*x_min)),
            ("x_max", JsonValue::Number(*x_max)),
            ("y_min", JsonValue::Number(*y_min)),
            ("y_max", JsonValue::Number(*y_max)),
        ]),
        Command::RangeGate {
            channel, min, max, ..
        } => JsonValue::object([
            ("kind", JsonValue::String("range".to_string())),
            ("channel", JsonValue::String(channel.clone())),
            ("min", JsonValue::Number(*min)),
            ("max", JsonValue::Number(*max)),
        ]),
        Command::PolygonGate {
            x_channel,
            y_channel,
            vertices,
            ..
        } => JsonValue::object([
            ("kind", JsonValue::String("polygon".to_string())),
            ("x_channel", JsonValue::String(x_channel.clone())),
            ("y_channel", JsonValue::String(y_channel.clone())),
            (
                "vertices",
                JsonValue::Array(
                    vertices
                        .iter()
                        .map(|vertex| point_json(vertex.x, vertex.y))
                        .collect(),
                ),
            ),
        ]),
        Command::UpdateRectangleGate { .. }
        | Command::UpdateRangeGate { .. }
        | Command::UpdatePolygonGate { .. } => JsonValue::Null,
    }
}

fn population_stats_json(
    sample: &SampleFrame,
    state: &WorkspaceState,
) -> Result<JsonValue, String> {
    let stats = compute_population_stats_table(sample, state).map_err(|error| error.to_string())?;
    Ok(JsonValue::Object(
        stats
            .into_iter()
            .map(|stats| {
                let key = stats_key(&stats.population_id);
                (key, population_stats_entry_json(stats))
            })
            .collect::<BTreeMap<_, _>>(),
    ))
}

fn population_stats_entry_json(stats: PopulationStats) -> JsonValue {
    JsonValue::object([
        ("key", JsonValue::String(stats_key(&stats.population_id))),
        ("population_id", JsonValue::String(stats.population_id)),
        (
            "parent_population",
            match stats.parent_population {
                Some(parent) => JsonValue::String(parent),
                None => JsonValue::Null,
            },
        ),
        (
            "matched_events",
            JsonValue::Number(stats.matched_events as f64),
        ),
        (
            "parent_events",
            JsonValue::Number(stats.parent_events as f64),
        ),
        (
            "frequency_of_all",
            JsonValue::Number(stats.frequency_of_all),
        ),
        (
            "frequency_of_parent",
            JsonValue::Number(stats.frequency_of_parent),
        ),
        (
            "channel_stats",
            JsonValue::Array(
                stats
                    .channel_stats
                    .into_iter()
                    .map(|channel| {
                        JsonValue::object([
                            ("channel", JsonValue::String(channel.channel)),
                            ("mean", optional_number_json(channel.mean)),
                            ("median", optional_number_json(channel.median)),
                            (
                                "geometric_mean",
                                optional_number_json(channel.geometric_mean),
                            ),
                            ("p5", optional_number_json(channel.percentile_5)),
                            ("p95", optional_number_json(channel.percentile_95)),
                            ("cv", optional_number_json(channel.cv)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

fn plots_json(
    sample: &SampleFrame,
    state: &WorkspaceState,
    command_log: &CommandLog,
    profile: &SampleAnalysisProfile,
    plot_specs: &[PlotSpec],
    plot_ranges: &BTreeMap<String, PlotRangeState>,
) -> Result<JsonValue, String> {
    let plots = plot_specs
        .iter()
        .map(|plot| {
            plot_json(
                sample,
                state,
                command_log,
                profile,
                plot,
                plot_ranges.get(&plot.id),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(JsonValue::Array(plots))
}

const HISTOGRAM_BIN_COUNT: usize = 32;

fn default_plot_specs(sample: &SampleFrame) -> Vec<PlotSpec> {
    let mut plots = Vec::new();

    if let Some((x_channel, y_channel)) = preferred_scatter_pair(sample) {
        plots.push(PlotSpec {
            id: plot_id_for_channels(x_channel, y_channel),
            title: format!("{x_channel} vs {y_channel}"),
            kind: PlotKind::Scatter,
            x_channel: x_channel.to_string(),
            y_channel: Some(y_channel.to_string()),
        });
    }

    if let Some((x_channel, y_channel)) = secondary_pair(sample, &plots) {
        plots.push(PlotSpec {
            id: plot_id_for_channels(&x_channel, &y_channel),
            title: format!("{x_channel} vs {y_channel}"),
            kind: PlotKind::Scatter,
            x_channel,
            y_channel: Some(y_channel),
        });
    }

    if let Some(channel) = histogram_channel(sample) {
        plots.push(PlotSpec {
            id: plot_id_for_histogram(&channel),
            title: format!("{channel} histogram"),
            kind: PlotKind::Histogram,
            x_channel: channel,
            y_channel: None,
        });
    }

    if plots.is_empty() {
        let channels = sample.channels();
        if channels.len() >= 2 {
            plots.push(PlotSpec {
                id: plot_id_for_channels(&channels[0], &channels[1]),
                title: format!("{} vs {}", channels[0], channels[1]),
                kind: PlotKind::Scatter,
                x_channel: channels[0].clone(),
                y_channel: Some(channels[1].clone()),
            });
        } else if let Some(channel) = channels.first() {
            plots.push(PlotSpec {
                id: plot_id_for_histogram(channel),
                title: format!("{channel} histogram"),
                kind: PlotKind::Histogram,
                x_channel: channel.clone(),
                y_channel: None,
            });
        }
    }

    plots
}

fn plot_json(
    sample: &SampleFrame,
    state: &WorkspaceState,
    command_log: &CommandLog,
    profile: &SampleAnalysisProfile,
    plot: &PlotSpec,
    view_range: Option<&PlotRangeState>,
) -> Result<JsonValue, String> {
    let auto_range = auto_plot_range(sample, plot)?;
    let range = view_range.unwrap_or(&auto_range);

    match plot.kind {
        PlotKind::Scatter => scatter_plot_json(sample, state, command_log, profile, plot, range),
        PlotKind::Histogram => {
            histogram_plot_json(sample, state, command_log, profile, plot, range)
        }
    }
}

fn scatter_plot_json(
    sample: &SampleFrame,
    state: &WorkspaceState,
    command_log: &CommandLog,
    profile: &SampleAnalysisProfile,
    plot: &PlotSpec,
    range: &PlotRangeState,
) -> Result<JsonValue, String> {
    let y_channel = plot
        .y_channel
        .as_deref()
        .ok_or_else(|| format!("scatter plot '{}' is missing y_channel", plot.id))?;
    let x_index = sample
        .channel_index(&plot.x_channel)
        .ok_or_else(|| format!("missing channel '{}'", plot.x_channel))?;
    let y_index = sample
        .channel_index(y_channel)
        .ok_or_else(|| format!("missing channel '{}'", y_channel))?;
    let gate_overlays = scatter_gate_overlays(command_log, profile, &plot.x_channel, y_channel)?;

    let sampled_indices = sampled_event_indices(sample.event_count(), SCATTER_POINT_LIMIT);
    let point_columns = point_columns_json(sample, x_index, y_index, &sampled_indices);
    let density_grid = scatter_density_grid_json(sample, x_index, y_index, range, &sampled_indices);
    let mut population_event_indices = BTreeMap::new();
    for population in state.populations.values() {
        population_event_indices.insert(
            population.population_id.clone(),
            JsonValue::Array(sampled_population_indices_json(
                &sampled_indices,
                &population.mask,
            )),
        );
    }

    Ok(JsonValue::object([
        ("kind", JsonValue::String("scatter".to_string())),
        ("id", JsonValue::String(plot.id.clone())),
        ("title", JsonValue::String(plot.title.clone())),
        ("x_channel", JsonValue::String(plot.x_channel.clone())),
        ("y_channel", JsonValue::String(y_channel.to_string())),
        ("view_summary", JsonValue::String(range.summary.clone())),
        (
            "total_event_count",
            JsonValue::Number(sample.event_count() as f64),
        ),
        (
            "rendered_event_count",
            JsonValue::Number(sampled_indices.len() as f64),
        ),
        ("point_limit", JsonValue::Number(SCATTER_POINT_LIMIT as f64)),
        (
            "decimated",
            JsonValue::Bool(sample.event_count() > sampled_indices.len()),
        ),
        ("point_columns", point_columns),
        ("density_grid", density_grid),
        (
            "population_event_indices",
            JsonValue::Object(population_event_indices),
        ),
        ("gate_overlays", JsonValue::Array(gate_overlays)),
        (
            "x_range",
            JsonValue::object([
                ("min", JsonValue::Number(range.x_min)),
                ("max", JsonValue::Number(range.x_max)),
            ]),
        ),
        (
            "y_range",
            JsonValue::object([
                ("min", JsonValue::Number(range.y_min)),
                ("max", JsonValue::Number(range.y_max)),
            ]),
        ),
    ]))
}

fn scatter_density_grid_json(
    sample: &SampleFrame,
    x_index: usize,
    y_index: usize,
    range: &PlotRangeState,
    event_indices: &[usize],
) -> JsonValue {
    let bin_count = SCATTER_DENSITY_BIN_COUNT.max(1);
    let x_span = range.x_max - range.x_min;
    let y_span = range.y_max - range.y_min;
    if event_indices.is_empty()
        || !range.x_min.is_finite()
        || !range.x_max.is_finite()
        || !range.y_min.is_finite()
        || !range.y_max.is_finite()
        || x_span <= 0.0
        || y_span <= 0.0
    {
        return JsonValue::object([
            ("x_bins", JsonValue::Number(0.0)),
            ("y_bins", JsonValue::Number(0.0)),
            (
                "source_event_count",
                JsonValue::Number(event_indices.len() as f64),
            ),
            ("binned_event_count", JsonValue::Number(0.0)),
            ("max_count", JsonValue::Number(0.0)),
            (
                "sampled",
                JsonValue::Bool(sample.event_count() > event_indices.len()),
            ),
            ("cells", JsonValue::Array(Vec::new())),
        ]);
    }

    let mut counts = vec![0u32; bin_count * bin_count];
    let mut binned_event_count = 0u64;
    for event_index in event_indices {
        let Some(row) = sample.events().get(*event_index) else {
            continue;
        };
        let x = row[x_index];
        let y = row[y_index];
        if !x.is_finite()
            || !y.is_finite()
            || x < range.x_min
            || x > range.x_max
            || y < range.y_min
            || y > range.y_max
        {
            continue;
        }

        let x_bin = if x >= range.x_max {
            bin_count - 1
        } else {
            (((x - range.x_min) / x_span) * bin_count as f64).floor() as usize
        }
        .min(bin_count - 1);
        let y_bin = if y >= range.y_max {
            bin_count - 1
        } else {
            (((y - range.y_min) / y_span) * bin_count as f64).floor() as usize
        }
        .min(bin_count - 1);

        counts[(y_bin * bin_count) + x_bin] += 1;
        binned_event_count += 1;
    }

    let max_count = counts.iter().copied().max().unwrap_or(0);
    let x_width = x_span / bin_count as f64;
    let y_width = y_span / bin_count as f64;
    let mut cells = Vec::new();
    if max_count > 0 {
        for y_bin in 0..bin_count {
            for x_bin in 0..bin_count {
                let count = counts[(y_bin * bin_count) + x_bin];
                if count == 0 {
                    continue;
                }

                let x_min = range.x_min + (x_bin as f64 * x_width);
                let y_min = range.y_min + (y_bin as f64 * y_width);
                cells.push(JsonValue::object([
                    ("x_min", JsonValue::Number(x_min)),
                    ("x_max", JsonValue::Number(x_min + x_width)),
                    ("y_min", JsonValue::Number(y_min)),
                    ("y_max", JsonValue::Number(y_min + y_width)),
                    ("count", JsonValue::Number(count as f64)),
                    (
                        "intensity",
                        JsonValue::Number(count as f64 / max_count as f64),
                    ),
                ]));
            }
        }
    }

    JsonValue::object([
        ("x_bins", JsonValue::Number(bin_count as f64)),
        ("y_bins", JsonValue::Number(bin_count as f64)),
        (
            "source_event_count",
            JsonValue::Number(event_indices.len() as f64),
        ),
        (
            "binned_event_count",
            JsonValue::Number(binned_event_count as f64),
        ),
        ("max_count", JsonValue::Number(max_count as f64)),
        (
            "sampled",
            JsonValue::Bool(sample.event_count() > event_indices.len()),
        ),
        ("cells", JsonValue::Array(cells)),
    ])
}

/// Number of segments each polygon edge is split into when a gate is drawn
/// under a different transform than the one it is bound to (straight edges in
/// the gate's space become curves on screen).
const POLYGON_OUTLINE_STEPS_PER_EDGE: usize = 24;

/// Re-express a gate coordinate from the gate's bound transform space in the
/// plot's current display space. Legacy unbound gates already live in display
/// space. Returns `None` if the value cannot be mapped.
fn gate_value_to_display(
    bound: Option<&ChannelTransform>,
    display: &ChannelTransform,
    value: f64,
) -> Option<f64> {
    match bound {
        None => Some(value),
        Some(bound) => ChannelTransform::map_between(bound, display, value).ok(),
    }
}

fn gate_space_matches_display(
    bound: Option<&ChannelTransform>,
    display: &ChannelTransform,
) -> bool {
    bound.is_none_or(|bound| bound == display)
}

fn effective_gate_transform_json(
    bound: Option<&ChannelTransform>,
    display: &ChannelTransform,
) -> JsonValue {
    bound.unwrap_or(display).to_json_value()
}

fn scatter_gate_overlays(
    command_log: &CommandLog,
    profile: &SampleAnalysisProfile,
    x_channel: &str,
    y_channel: &str,
) -> Result<Vec<JsonValue>, String> {
    let display_x = profile.transform_for(x_channel);
    let display_y = profile.transform_for(y_channel);
    Ok(command_log
        .effective_commands()
        .map_err(|error| error.to_string())?
        .iter()
        .filter_map(|effective| {
            let (bound_x, bound_y) = effective.command.bound_transforms();
            let to_display = |x: f64, y: f64| -> Option<(f64, f64)> {
                Some((
                    gate_value_to_display(bound_x, &display_x, x)?,
                    gate_value_to_display(bound_y, &display_y, y)?,
                ))
            };
            match &effective.command {
                Command::RectangleGate {
                    population_id,
                    parent_population,
                    x_channel: gate_x_channel,
                    y_channel: gate_y_channel,
                    x_min,
                    x_max,
                    y_min,
                    y_max,
                    ..
                } if gate_x_channel == x_channel && gate_y_channel == y_channel => {
                    // Transforms are monotone, so a rectangle stays a rectangle.
                    let (x_min, y_min) = to_display(*x_min, *y_min)?;
                    let (x_max, y_max) = to_display(*x_max, *y_max)?;
                    Some(JsonValue::object([
                        ("kind", JsonValue::String("rectangle".to_string())),
                        ("population_id", JsonValue::String(population_id.clone())),
                        (
                            "parent_population",
                            optional_string_json(parent_population.as_ref()),
                        ),
                        (
                            "vertices",
                            JsonValue::Array(vec![
                                point_json(x_min, y_min),
                                point_json(x_max, y_min),
                                point_json(x_max, y_max),
                                point_json(x_min, y_max),
                                point_json(x_min, y_min),
                            ]),
                        ),
                        (
                            "x_transform",
                            effective_gate_transform_json(bound_x, &display_x),
                        ),
                        (
                            "y_transform",
                            effective_gate_transform_json(bound_y, &display_y),
                        ),
                    ]))
                }
                Command::PolygonGate {
                    population_id,
                    parent_population,
                    x_channel: gate_x_channel,
                    y_channel: gate_y_channel,
                    vertices,
                    ..
                } if gate_x_channel == x_channel && gate_y_channel == y_channel => {
                    let mapped = vertices
                        .iter()
                        .map(|vertex| to_display(vertex.x, vertex.y))
                        .collect::<Option<Vec<_>>>()?;
                    let mut overlay_vertices = mapped
                        .iter()
                        .map(|(x, y)| point_json(*x, *y))
                        .collect::<Vec<_>>();
                    if let Some((x, y)) = mapped.first() {
                        overlay_vertices.push(point_json(*x, *y));
                    }

                    let mut entries = vec![
                        ("kind", JsonValue::String("polygon".to_string())),
                        ("population_id", JsonValue::String(population_id.clone())),
                        (
                            "parent_population",
                            optional_string_json(parent_population.as_ref()),
                        ),
                        ("vertices", JsonValue::Array(overlay_vertices)),
                        (
                            "x_transform",
                            effective_gate_transform_json(bound_x, &display_x),
                        ),
                        (
                            "y_transform",
                            effective_gate_transform_json(bound_y, &display_y),
                        ),
                    ];
                    if !(gate_space_matches_display(bound_x, &display_x)
                        && gate_space_matches_display(bound_y, &display_y))
                    {
                        // Densify edges in gate space so the drawn outline
                        // follows the true (curved) boundary on this display.
                        let mut outline = Vec::new();
                        for (index, start) in vertices.iter().enumerate() {
                            let end = &vertices[(index + 1) % vertices.len()];
                            for step in 0..POLYGON_OUTLINE_STEPS_PER_EDGE {
                                let t = step as f64 / POLYGON_OUTLINE_STEPS_PER_EDGE as f64;
                                let (x, y) = to_display(
                                    start.x + (end.x - start.x) * t,
                                    start.y + (end.y - start.y) * t,
                                )?;
                                outline.push(point_json(x, y));
                            }
                        }
                        if let Some((x, y)) = mapped.first() {
                            outline.push(point_json(*x, *y));
                        }
                        entries.push(("outline", JsonValue::Array(outline)));
                    }
                    Some(JsonValue::object(entries))
                }
                _ => None,
            }
        })
        .collect())
}

fn point_json(x: f64, y: f64) -> JsonValue {
    JsonValue::object([("x", JsonValue::Number(x)), ("y", JsonValue::Number(y))])
}

fn optional_string_json(value: Option<&String>) -> JsonValue {
    value
        .map(|value| JsonValue::String(value.clone()))
        .unwrap_or(JsonValue::Null)
}

fn histogram_plot_json(
    sample: &SampleFrame,
    state: &WorkspaceState,
    command_log: &CommandLog,
    profile: &SampleAnalysisProfile,
    plot: &PlotSpec,
    range: &PlotRangeState,
) -> Result<JsonValue, String> {
    let channel_index = sample
        .channel_index(&plot.x_channel)
        .ok_or_else(|| format!("missing channel '{}'", plot.x_channel))?;
    let all_bins = histogram_bins(
        sample,
        channel_index,
        range.x_min,
        range.x_max,
        HISTOGRAM_BIN_COUNT,
        None,
    );
    let mut population_bins = BTreeMap::new();
    population_bins.insert("__all__".to_string(), JsonValue::Array(all_bins.clone()));
    for population in state.populations.values() {
        population_bins.insert(
            population.population_id.clone(),
            JsonValue::Array(histogram_bins(
                sample,
                channel_index,
                range.x_min,
                range.x_max,
                HISTOGRAM_BIN_COUNT,
                Some(&population.mask),
            )),
        );
    }

    Ok(JsonValue::object([
        ("kind", JsonValue::String("histogram".to_string())),
        ("id", JsonValue::String(plot.id.clone())),
        ("title", JsonValue::String(plot.title.clone())),
        ("x_channel", JsonValue::String(plot.x_channel.clone())),
        ("y_channel", JsonValue::String("Count".to_string())),
        ("view_summary", JsonValue::String(range.summary.clone())),
        ("all_bins", JsonValue::Array(all_bins)),
        ("population_bins", JsonValue::Object(population_bins)),
        (
            "range_overlays",
            JsonValue::Array(histogram_range_overlays(
                command_log,
                profile,
                &plot.x_channel,
            )?),
        ),
        (
            "x_range",
            JsonValue::object([
                ("min", JsonValue::Number(range.x_min)),
                ("max", JsonValue::Number(range.x_max)),
            ]),
        ),
        (
            "y_range",
            JsonValue::object([
                ("min", JsonValue::Number(range.y_min)),
                ("max", JsonValue::Number(range.y_max)),
            ]),
        ),
    ]))
}

fn histogram_range_overlays(
    command_log: &CommandLog,
    profile: &SampleAnalysisProfile,
    channel: &str,
) -> Result<Vec<JsonValue>, String> {
    let display = profile.transform_for(channel);
    Ok(command_log
        .effective_commands()
        .map_err(|error| error.to_string())?
        .iter()
        .filter_map(|effective| match &effective.command {
            Command::RangeGate {
                population_id,
                parent_population,
                channel: gate_channel,
                min,
                max,
                transform,
                ..
            } if gate_channel == channel => {
                let min = gate_value_to_display(transform.as_ref(), &display, *min)?;
                let max = gate_value_to_display(transform.as_ref(), &display, *max)?;
                Some(JsonValue::object([
                    ("kind", JsonValue::String("range".to_string())),
                    ("population_id", JsonValue::String(population_id.clone())),
                    (
                        "parent_population",
                        optional_string_json(parent_population.as_ref()),
                    ),
                    ("min", JsonValue::Number(min)),
                    ("max", JsonValue::Number(max)),
                    (
                        "transform",
                        effective_gate_transform_json(transform.as_ref(), &display),
                    ),
                ]))
            }
            _ => None,
        })
        .collect())
}

fn auto_plot_range(sample: &SampleFrame, plot: &PlotSpec) -> Result<PlotRangeState, String> {
    match plot.kind {
        PlotKind::Scatter => {
            let y_channel = plot
                .y_channel
                .as_deref()
                .ok_or_else(|| format!("scatter plot '{}' is missing y_channel", plot.id))?;
            let x_index = sample
                .channel_index(&plot.x_channel)
                .ok_or_else(|| format!("missing channel '{}'", plot.x_channel))?;
            let y_index = sample
                .channel_index(y_channel)
                .ok_or_else(|| format!("missing channel '{}'", y_channel))?;
            let (x_min, x_max) = axis_bounds(sample, x_index);
            let (y_min, y_max) = axis_bounds(sample, y_index);
            Ok(PlotRangeState {
                x_min,
                x_max,
                y_min,
                y_max,
                summary: "Auto extents".to_string(),
            })
        }
        PlotKind::Histogram => {
            histogram_range_for_mask(sample, plot, None, 0.08, "Auto extents".to_string())
        }
    }
}

fn histogram_range_for_mask(
    sample: &SampleFrame,
    plot: &PlotSpec,
    mask: Option<&BitMask>,
    padding_fraction: f64,
    summary: String,
) -> Result<PlotRangeState, String> {
    let channel_index = sample
        .channel_index(&plot.x_channel)
        .ok_or_else(|| format!("missing channel '{}'", plot.x_channel))?;
    let Some((value_min, value_max)) = channel_bounds(sample, channel_index, mask) else {
        return Ok(PlotRangeState {
            x_min: 0.0,
            x_max: 1.0,
            y_min: 0.0,
            y_max: 1.0,
            summary,
        });
    };
    let (x_min, x_max) = padded_bounds(value_min, value_max, padding_fraction);
    let bins = histogram_bins(
        sample,
        channel_index,
        x_min,
        x_max,
        HISTOGRAM_BIN_COUNT,
        mask,
    );
    let max_count = bins
        .iter()
        .filter_map(|bin| bin.get("count").and_then(JsonValue::as_f64))
        .fold(0.0, f64::max);
    Ok(PlotRangeState {
        x_min,
        x_max,
        y_min: 0.0,
        y_max: (max_count * 1.08).max(1.0),
        summary,
    })
}

fn focus_plot_range(
    sample: &SampleFrame,
    state: &WorkspaceState,
    plot: &PlotSpec,
    population_id: &str,
    padding_fraction: f64,
) -> Result<PlotRangeState, String> {
    if !padding_fraction.is_finite() || padding_fraction <= 0.0 {
        return Err("plot focus padding_fraction must be a positive finite number".to_string());
    }

    let focus_mask = if population_id == "__all__" {
        None
    } else {
        match state.populations.get(population_id) {
            Some(population) => Some(&population.mask),
            None => {
                let mut fallback = auto_plot_range(sample, plot)?;
                fallback.summary = format!("Auto extents ({population_id} unavailable)");
                return Ok(fallback);
            }
        }
    };
    let summary = if population_id == "__all__" {
        "Focused on All Events".to_string()
    } else {
        format!("Focused on {population_id}")
    };

    match plot.kind {
        PlotKind::Scatter => {
            let y_channel = plot
                .y_channel
                .as_deref()
                .ok_or_else(|| format!("scatter plot '{}' is missing y_channel", plot.id))?;
            let x_index = sample
                .channel_index(&plot.x_channel)
                .ok_or_else(|| format!("missing channel '{}'", plot.x_channel))?;
            let y_index = sample
                .channel_index(y_channel)
                .ok_or_else(|| format!("missing channel '{}'", y_channel))?;

            let Some((x_min, x_max, y_min, y_max)) =
                plot_bounds(sample, x_index, y_index, focus_mask)
            else {
                let mut fallback = auto_plot_range(sample, plot)?;
                fallback.summary = if population_id == "__all__" {
                    "Auto extents".to_string()
                } else {
                    format!("Auto extents ({population_id} unavailable)")
                };
                return Ok(fallback);
            };

            let (x_min, x_max) = padded_bounds(x_min, x_max, padding_fraction);
            let (y_min, y_max) = padded_bounds(y_min, y_max, padding_fraction);
            Ok(PlotRangeState {
                x_min,
                x_max,
                y_min,
                y_max,
                summary,
            })
        }
        PlotKind::Histogram => {
            histogram_range_for_mask(sample, plot, focus_mask, padding_fraction, summary)
        }
    }
}

fn scale_plot_range(range: &PlotRangeState, factor: f64) -> Result<PlotRangeState, String> {
    if !factor.is_finite() || factor <= 0.0 {
        return Err("plot scale factor must be a positive finite number".to_string());
    }

    let x_center = (range.x_min + range.x_max) / 2.0;
    let y_center = (range.y_min + range.y_max) / 2.0;
    let x_half = ((range.x_max - range.x_min) / 2.0).max(1e-6) * factor;
    let y_half = ((range.y_max - range.y_min) / 2.0).max(1e-6) * factor;
    Ok(PlotRangeState {
        x_min: x_center - x_half,
        x_max: x_center + x_half,
        y_min: y_center - y_half,
        y_max: y_center + y_half,
        summary: if factor < 1.0 {
            format!("Zoomed in ({factor:.2}x)")
        } else {
            format!("Zoomed out ({factor:.2}x)")
        },
    })
}

fn pan_plot_range(
    range: &PlotRangeState,
    x_delta: f64,
    y_delta: f64,
) -> Result<PlotRangeState, String> {
    if !x_delta.is_finite() || !y_delta.is_finite() {
        return Err("plot pan deltas must be finite numbers".to_string());
    }

    let next = PlotRangeState {
        x_min: range.x_min + x_delta,
        x_max: range.x_max + x_delta,
        y_min: range.y_min + y_delta,
        y_max: range.y_max + y_delta,
        summary: "Panned view".to_string(),
    };
    if !next.x_min.is_finite()
        || !next.x_max.is_finite()
        || !next.y_min.is_finite()
        || !next.y_max.is_finite()
    {
        return Err("plot pan produced a non-finite range".to_string());
    }

    Ok(next)
}

fn set_plot_range(
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
) -> Result<PlotRangeState, String> {
    if !x_min.is_finite() || !x_max.is_finite() || !y_min.is_finite() || !y_max.is_finite() {
        return Err("plot range bounds must be finite numbers".to_string());
    }
    if x_min == x_max || y_min == y_max {
        return Err("plot range bounds must be distinct on both axes".to_string());
    }

    Ok(PlotRangeState {
        x_min: x_min.min(x_max),
        x_max: x_min.max(x_max),
        y_min: y_min.min(y_max),
        y_max: y_min.max(y_max),
        summary: "Manual view range".to_string(),
    })
}

fn plot_bounds(
    sample: &SampleFrame,
    x_index: usize,
    y_index: usize,
    mask: Option<&BitMask>,
) -> Option<(f64, f64, f64, f64)> {
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut any = false;

    for (event_index, row) in sample.events().iter().enumerate() {
        if mask.is_some_and(|mask| !mask.contains(event_index)) {
            continue;
        }
        any = true;
        x_min = x_min.min(row[x_index]);
        x_max = x_max.max(row[x_index]);
        y_min = y_min.min(row[y_index]);
        y_max = y_max.max(row[y_index]);
    }

    any.then_some((x_min, x_max, y_min, y_max))
}

fn padded_bounds(min: f64, max: f64, padding_fraction: f64) -> (f64, f64) {
    if min == max {
        return (min - 1.0, max + 1.0);
    }

    let padding = (max - min) * padding_fraction;
    (min - padding, max + padding)
}

fn preferred_scatter_pair(sample: &SampleFrame) -> Option<(&str, &str)> {
    [
        ("FSC-A", "SSC-A"),
        ("FSC", "SSC"),
        ("FSC-H", "SSC-H"),
        ("FSC-A", "SSC-H"),
        ("FSC-H", "SSC-A"),
    ]
    .into_iter()
    .find(|(x_channel, y_channel)| {
        sample.channel_index(x_channel).is_some() && sample.channel_index(y_channel).is_some()
    })
}

fn secondary_pair(sample: &SampleFrame, plots: &[PlotSpec]) -> Option<(String, String)> {
    let primary_channels = plots.first().and_then(|plot| {
        plot.y_channel
            .as_deref()
            .map(|y_channel| (plot.x_channel.as_str(), y_channel))
    });

    let fluorescence_channels = sample
        .channels()
        .iter()
        .filter(|channel| !is_time_channel(channel) && !is_structural_channel(channel))
        .filter(|channel| match primary_channels {
            Some((x_channel, y_channel)) => {
                channel.as_str() != x_channel && channel.as_str() != y_channel
            }
            None => true,
        })
        .cloned()
        .collect::<Vec<_>>();
    if fluorescence_channels.len() >= 2 {
        return Some((
            fluorescence_channels[0].clone(),
            fluorescence_channels[1].clone(),
        ));
    }

    let fallback_channels = sample
        .channels()
        .iter()
        .filter(|channel| !is_time_channel(channel))
        .filter(|channel| match primary_channels {
            Some((x_channel, y_channel)) => {
                channel.as_str() != x_channel && channel.as_str() != y_channel
            }
            None => true,
        })
        .cloned()
        .collect::<Vec<_>>();
    if fallback_channels.len() >= 2 {
        return Some((fallback_channels[0].clone(), fallback_channels[1].clone()));
    }

    None
}

fn histogram_channel(sample: &SampleFrame) -> Option<String> {
    sample
        .channels()
        .iter()
        .find(|channel| !is_time_channel(channel) && !is_structural_channel(channel))
        .cloned()
        .or_else(|| {
            sample
                .channels()
                .iter()
                .find(|channel| !is_time_channel(channel))
                .cloned()
        })
}

fn plot_id_for_channels(x_channel: &str, y_channel: &str) -> String {
    format!(
        "plot_{}_{}",
        sanitize_plot_segment(x_channel),
        sanitize_plot_segment(y_channel)
    )
}

fn plot_id_for_histogram(channel: &str) -> String {
    format!("hist_{}", sanitize_plot_segment(channel))
}

fn sanitize_plot_segment(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut previous_was_underscore = false;
    for ch in value.chars() {
        let lowered = ch.to_ascii_lowercase();
        if lowered.is_ascii_alphanumeric() {
            output.push(lowered);
            previous_was_underscore = false;
            continue;
        }

        if !previous_was_underscore && !output.is_empty() {
            output.push('_');
            previous_was_underscore = true;
        }
    }

    while output.ends_with('_') {
        output.pop();
    }

    if output.is_empty() {
        "plot".to_string()
    } else {
        output
    }
}

fn is_time_channel(channel: &str) -> bool {
    channel.eq_ignore_ascii_case("time") || channel.to_ascii_lowercase().contains("time")
}

fn is_structural_channel(channel: &str) -> bool {
    let lowered = channel.to_ascii_lowercase();
    lowered.starts_with("fsc") || lowered.starts_with("ssc")
}

fn parse_import_paths(file_paths_json: &str) -> Result<Vec<String>, String> {
    let value = JsonValue::parse(file_paths_json).map_err(|error| error.to_string())?;
    let values = value
        .as_array()
        .ok_or_else(|| "file import payload must be a JSON array".to_string())?;

    let mut paths = Vec::with_capacity(values.len());
    for value in values {
        let path = value
            .as_str()
            .ok_or_else(|| "file import payload must contain only strings".to_string())?;
        if !path.trim().is_empty() {
            paths.push(path.to_string());
        }
    }

    if paths.is_empty() {
        return Err("import requires at least one file path".to_string());
    }

    Ok(paths)
}

fn parse_fcs_data_sets_for_import(path: &str, bytes: &[u8]) -> Result<Vec<FcsFile>, String> {
    match parse_fcs_data_sets(bytes) {
        Ok(data_sets) => Ok(data_sets),
        Err(chain_error) => {
            let first = parse_fcs(bytes).map_err(|error| {
                format!(
                    "failed to parse FCS file '{}': {error}; chained data-set parse also failed: {chain_error}",
                    path
                )
            })?;
            Ok(vec![first])
        }
    }
}

fn next_sample_id_for_data_set(
    path: &str,
    data_set_index: usize,
    data_set_count: usize,
    sample_info: &BTreeMap<String, DesktopSampleInfo>,
) -> String {
    let path = Path::new(path);
    let base = path
        .file_stem()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("sample");

    let base = if data_set_count > 1 {
        format!("{base}-data-set-{}", data_set_index + 1)
    } else {
        base.to_string()
    };
    let mut candidate = base.clone();
    let mut suffix = 2usize;
    while sample_info.contains_key(&candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

fn sample_display_name(path: &str) -> String {
    let path = Path::new(path);
    path.file_name()
        .and_then(|value| value.to_str())
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

fn sample_display_name_for_data_set(
    path: &str,
    data_set_index: usize,
    data_set_count: usize,
    acquisition: &FcsAcquisitionMetadata,
) -> String {
    let base = sample_display_name(path);
    if data_set_count <= 1 {
        return base;
    }

    let mut label = format!("{base} #{}", data_set_index + 1);
    if let Some(well_id) = acquisition.well_id.as_deref() {
        label.push_str(&format!(" ({well_id})"));
    } else if let Some(sample_number) = acquisition.sample_number.as_deref() {
        label.push_str(&format!(" (sample {sample_number})"));
    }
    label
}

fn compensation_matrix_hash(compensation: Option<&CompensationMatrix>) -> u64 {
    let mut hasher = StableHasher::new();
    hasher.update_bool(compensation.is_some());
    if let Some(matrix) = compensation {
        hasher.update_str(&matrix.source_key);
        hasher.update_u64(matrix.dimension as u64);
        hasher.update_u64(matrix.parameter_names.len() as u64);
        for parameter_name in &matrix.parameter_names {
            hasher.update_str(parameter_name);
        }
        hasher.update_u64(matrix.values.len() as u64);
        for value in &matrix.values {
            hasher.update(&value.to_le_bytes());
        }
    }
    hasher.finish_u64()
}

fn acquisition_metadata_hash(acquisition: &FcsAcquisitionMetadata) -> u64 {
    let mut hasher = StableHasher::new();
    for value in [
        acquisition.file_name.as_deref(),
        acquisition.date.as_deref(),
        acquisition.begin_time.as_deref(),
        acquisition.end_time.as_deref(),
        acquisition.cytometer.as_deref(),
        acquisition.cytometer_serial_number.as_deref(),
        acquisition.source.as_deref(),
        acquisition.sample_id.as_deref(),
        acquisition.sample_number.as_deref(),
        acquisition.experiment.as_deref(),
        acquisition.operator.as_deref(),
        acquisition.plate_id.as_deref(),
        acquisition.well_id.as_deref(),
    ] {
        hasher.update_bool(value.is_some());
        if let Some(value) = value {
            hasher.update_str(value);
        }
    }
    hasher.finish_u64()
}

const SCATTER_POINT_LIMIT: usize = 20_000;
const SCATTER_DENSITY_BIN_COUNT: usize = 48;
const COMPARISON_CACHE_LIMIT: usize = 32;

fn point_columns_json(
    sample: &SampleFrame,
    x_index: usize,
    y_index: usize,
    event_indices: &[usize],
) -> JsonValue {
    let mut rendered_event_indices = Vec::with_capacity(event_indices.len());
    let mut x_values = Vec::with_capacity(event_indices.len());
    let mut y_values = Vec::with_capacity(event_indices.len());

    for event_index in event_indices {
        let Some(row) = sample.events().get(*event_index) else {
            continue;
        };
        rendered_event_indices.push(JsonValue::Number(*event_index as f64));
        x_values.push(JsonValue::Number(row[x_index]));
        y_values.push(JsonValue::Number(row[y_index]));
    }

    JsonValue::object([
        ("event_indices", JsonValue::Array(rendered_event_indices)),
        ("x_values", JsonValue::Array(x_values)),
        ("y_values", JsonValue::Array(y_values)),
    ])
}

fn sampled_event_indices(event_count: usize, limit: usize) -> Vec<usize> {
    if event_count == 0 {
        return Vec::new();
    }
    if limit == 0 {
        return Vec::new();
    }
    if event_count <= limit {
        return (0..event_count).collect();
    }
    if limit == 1 {
        return vec![0];
    }

    (0..limit)
        .map(|rank| rank * (event_count - 1) / (limit - 1))
        .collect()
}

fn sampled_population_indices_json(sampled_indices: &[usize], mask: &BitMask) -> Vec<JsonValue> {
    sampled_indices
        .iter()
        .copied()
        .filter(|event_index| mask.contains(*event_index))
        .map(|event_index| JsonValue::Number(event_index as f64))
        .collect()
}

fn histogram_bins(
    sample: &SampleFrame,
    channel_index: usize,
    x_min: f64,
    x_max: f64,
    bin_count: usize,
    mask: Option<&BitMask>,
) -> Vec<JsonValue> {
    let width = ((x_max - x_min) / bin_count.max(1) as f64).max(1e-9);
    let mut counts = vec![0u64; bin_count.max(1)];

    for (event_index, row) in sample.events().iter().enumerate() {
        if mask.is_some_and(|mask| !mask.contains(event_index)) {
            continue;
        }
        let value = row[channel_index];
        if value < x_min || value > x_max {
            continue;
        }
        let mut index = if value >= x_max {
            counts.len() - 1
        } else {
            ((value - x_min) / width).floor() as usize
        };
        if index >= counts.len() {
            index = counts.len() - 1;
        }
        counts[index] += 1;
    }

    counts
        .into_iter()
        .enumerate()
        .map(|(index, count)| {
            let start = x_min + (index as f64 * width);
            let end = if index + 1 == bin_count.max(1) {
                x_max
            } else {
                start + width
            };
            JsonValue::object([
                ("x0", JsonValue::Number(start)),
                ("x1", JsonValue::Number(end)),
                ("count", JsonValue::Number(count as f64)),
            ])
        })
        .collect()
}

fn channel_bounds(
    sample: &SampleFrame,
    index: usize,
    mask: Option<&BitMask>,
) -> Option<(f64, f64)> {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut any = false;

    for (event_index, row) in sample.events().iter().enumerate() {
        if mask.is_some_and(|mask| !mask.contains(event_index)) {
            continue;
        }
        any = true;
        min = min.min(row[index]);
        max = max.max(row[index]);
    }

    any.then_some((min, max))
}

fn axis_bounds(sample: &SampleFrame, index: usize) -> (f64, f64) {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for row in sample.events() {
        min = min.min(row[index]);
        max = max.max(row[index]);
    }
    if min == max {
        (min - 1.0, max + 1.0)
    } else {
        let padding = (max - min) * 0.08;
        (min - padding, max + padding)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DesktopSession, SCATTER_DENSITY_BIN_COUNT, SCATTER_POINT_LIMIT, bootstrap_json_string,
        flowjoish_desktop_session_apply_active_template_to_other_samples,
        flowjoish_desktop_session_dispatch_json, flowjoish_desktop_session_export_batch_stats_csv,
        flowjoish_desktop_session_export_population_comparison_csv,
        flowjoish_desktop_session_export_population_derived_metric_csv,
        flowjoish_desktop_session_export_population_group_summary_csv,
        flowjoish_desktop_session_export_stats_csv, flowjoish_desktop_session_free,
        flowjoish_desktop_session_load_workspace, flowjoish_desktop_session_new,
        flowjoish_desktop_session_redo, flowjoish_desktop_session_save_workspace,
        flowjoish_desktop_session_select_sample, flowjoish_desktop_session_set_derived_metric_json,
        flowjoish_desktop_session_set_sample_group_label, flowjoish_desktop_session_undo,
        flowjoish_string_free,
    };
    use std::ffi::{CStr, CString};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use flowjoish_core::JsonValue;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {actual} to be close to {expected}"
        );
    }

    #[test]
    fn bootstrap_json_is_valid_and_contains_stack() {
        let payload = bootstrap_json_string();
        let parsed = JsonValue::parse(&payload).expect("valid bootstrap json");

        assert_eq!(
            parsed.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            parsed
                .get("stack")
                .and_then(|stack| stack.get("desktop"))
                .and_then(JsonValue::as_str),
            Some("Qt/QML")
        );
    }

    #[test]
    fn session_dispatches_commands_and_updates_snapshot() {
        let mut session = DesktopSession::new().expect("session");
        let command = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(35.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(35.0)),
        ])
        .stringify_canonical();

        let snapshot = session.dispatch_json(&command);
        assert_eq!(
            snapshot.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            snapshot.get("can_undo").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            snapshot.get("can_redo").and_then(JsonValue::as_bool),
            Some(false)
        );
    }

    #[test]
    fn session_dispatches_quadrant_gate_as_four_replayable_rectangles() {
        let sample_path = write_temp_test_fcs(
            "quadrant-sample",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![
                    vec![10.0, 10.0],
                    vec![90.0, 10.0],
                    vec![90.0, 90.0],
                    vec![10.0, 90.0],
                ],
                None,
            ),
        );
        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let command = JsonValue::object([
            ("kind", JsonValue::String("quadrant_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("quadrant-sample".to_string()),
            ),
            (
                "base_population_id",
                JsonValue::String("annexin_quadrants".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_threshold", JsonValue::Number(50.0)),
            ("x_max", JsonValue::Number(100.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_threshold", JsonValue::Number(50.0)),
            ("y_max", JsonValue::Number(100.0)),
        ])
        .stringify_canonical();

        let snapshot = session.dispatch_json(&command);
        assert_eq!(
            snapshot.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            snapshot.get("command_count").and_then(JsonValue::as_u64),
            Some(4)
        );
        let stats = snapshot
            .get("population_stats")
            .expect("population stats for quadrant gates");
        for population_key in [
            "annexin_quadrants_x_low_y_low",
            "annexin_quadrants_x_high_y_low",
            "annexin_quadrants_x_high_y_high",
            "annexin_quadrants_x_low_y_high",
        ] {
            assert_eq!(
                stats
                    .get(population_key)
                    .and_then(|value| value.get("matched_events"))
                    .and_then(JsonValue::as_u64),
                Some(1),
                "{population_key} should contain one event"
            );
        }
        assert_eq!(
            snapshot
                .get("gate_template_readiness")
                .and_then(|readiness| readiness.get("command_count"))
                .and_then(JsonValue::as_u64),
            Some(4)
        );

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn session_rejects_degenerate_quadrant_thresholds_without_partial_commands() {
        let mut session = DesktopSession::new().expect("session");
        let command = JsonValue::object([
            ("kind", JsonValue::String("quadrant_gate".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            (
                "base_population_id",
                JsonValue::String("bad_quadrants".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_threshold", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(100.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_threshold", JsonValue::Number(50.0)),
            ("y_max", JsonValue::Number(100.0)),
        ])
        .stringify_canonical();

        let snapshot = session.dispatch_json(&command);
        assert_eq!(
            snapshot.get("status").and_then(JsonValue::as_str),
            Some("error")
        );
        let recovered = session.snapshot_value().expect("snapshot");
        assert_eq!(
            recovered.get("command_count").and_then(JsonValue::as_u64),
            Some(0)
        );
    }

    #[test]
    fn session_dispatches_histogram_range_gate() {
        let mut session = DesktopSession::new().expect("session");
        let command = JsonValue::object([
            ("kind", JsonValue::String("range_gate".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            ("population_id", JsonValue::String("cd3_high".to_string())),
            ("parent_population", JsonValue::Null),
            ("channel", JsonValue::String("CD3".to_string())),
            ("min", JsonValue::Number(5.0)),
            ("max", JsonValue::Number(9.0)),
        ])
        .stringify_canonical();

        let snapshot = session.dispatch_json(&command);
        assert_eq!(
            snapshot.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            snapshot.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            snapshot
                .get("population_stats")
                .and_then(|value| value.get("cd3_high"))
                .and_then(|value| value.get("matched_events"))
                .and_then(JsonValue::as_u64),
            Some(2)
        );
        let histogram = snapshot
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| {
                plots
                    .iter()
                    .find(|plot| plot.get("kind").and_then(JsonValue::as_str) == Some("histogram"))
            })
            .expect("histogram plot");
        assert!(
            histogram
                .get("population_bins")
                .and_then(|bins| bins.get("cd3_high"))
                .and_then(JsonValue::as_array)
                .is_some(),
            "histogram should expose bins for the range-gated population"
        );
        let overlays = histogram
            .get("range_overlays")
            .and_then(JsonValue::as_array)
            .expect("range overlays");
        assert_eq!(overlays.len(), 1);
        assert_eq!(
            overlays[0].get("kind").and_then(JsonValue::as_str),
            Some("range")
        );
        assert_eq!(
            overlays[0].get("population_id").and_then(JsonValue::as_str),
            Some("cd3_high")
        );
        assert_eq!(
            overlays[0].get("min").and_then(JsonValue::as_f64),
            Some(5.0)
        );
        assert_eq!(
            overlays[0].get("max").and_then(JsonValue::as_f64),
            Some(9.0)
        );
    }

    #[test]
    fn session_dispatches_gate_updates_and_refreshes_effective_overlays() {
        let mut session = DesktopSession::new().expect("session");
        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(35.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(35.0)),
        ])
        .stringify_canonical();
        let before = session.dispatch_json(&gate);
        let before_matched = before
            .get("population_stats")
            .and_then(|value| value.get("lymphocytes"))
            .and_then(|value| value.get("matched_events"))
            .and_then(JsonValue::as_u64)
            .expect("initial matched events");

        let update = JsonValue::object([
            (
                "kind",
                JsonValue::String("update_rectangle_gate".to_string()),
            ),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(15.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(15.0)),
        ])
        .stringify_canonical();
        let after = session.dispatch_json(&update);
        assert_eq!(
            after.get("command_count").and_then(JsonValue::as_u64),
            Some(2)
        );
        let after_matched = after
            .get("population_stats")
            .and_then(|value| value.get("lymphocytes"))
            .and_then(|value| value.get("matched_events"))
            .and_then(JsonValue::as_u64)
            .expect("updated matched events");
        assert!(after_matched < before_matched);

        let population = after
            .get("populations")
            .and_then(JsonValue::as_array)
            .and_then(|values| {
                values.iter().find(|value| {
                    value.get("key").and_then(JsonValue::as_str) == Some("lymphocytes")
                })
            })
            .expect("updated population");
        assert_eq!(
            population.get("gate_kind").and_then(JsonValue::as_str),
            Some("rectangle")
        );
        assert_eq!(
            population
                .get("gate_geometry")
                .and_then(|value| value.get("x_max"))
                .and_then(JsonValue::as_f64),
            Some(15.0)
        );

        let scatter = after
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| {
                plots.iter().find(|plot| {
                    plot.get("id").and_then(JsonValue::as_str) == Some("plot_fsc_a_ssc_a")
                })
            })
            .expect("scatter plot");
        let overlays = scatter
            .get("gate_overlays")
            .and_then(JsonValue::as_array)
            .expect("gate overlays");
        assert_eq!(overlays.len(), 1);
        assert!(
            overlays[0]
                .get("vertices")
                .and_then(JsonValue::as_array)
                .expect("vertices")
                .iter()
                .any(|vertex| vertex.get("x").and_then(JsonValue::as_f64) == Some(15.0)),
            "overlay should use the edited rectangle bounds"
        );
    }

    #[test]
    fn session_undo_and_redo_update_command_state() {
        let mut session = DesktopSession::new().expect("session");
        let command = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(35.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(35.0)),
        ])
        .stringify_canonical();

        session.dispatch_json(&command);
        let undone = session.undo();
        assert_eq!(
            undone.get("command_count").and_then(JsonValue::as_u64),
            Some(0)
        );
        assert_eq!(
            undone.get("can_undo").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            undone.get("can_redo").and_then(JsonValue::as_bool),
            Some(true)
        );

        let redone = session.redo();
        assert_eq!(
            redone.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            redone.get("can_undo").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            redone.get("can_redo").and_then(JsonValue::as_bool),
            Some(false)
        );
    }

    #[test]
    fn ffi_session_dispatch_round_trips() {
        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let command = CString::new(
            JsonValue::object([
                ("kind", JsonValue::String("rectangle_gate".to_string())),
                ("sample_id", JsonValue::String("desktop-demo".to_string())),
                (
                    "population_id",
                    JsonValue::String("lymphocytes".to_string()),
                ),
                ("parent_population", JsonValue::Null),
                ("x_channel", JsonValue::String("FSC-A".to_string())),
                ("y_channel", JsonValue::String("SSC-A".to_string())),
                ("x_min", JsonValue::Number(0.0)),
                ("x_max", JsonValue::Number(35.0)),
                ("y_min", JsonValue::Number(0.0)),
                ("y_max", JsonValue::Number(35.0)),
            ])
            .stringify_canonical(),
        )
        .expect("command json");

        let payload = flowjoish_desktop_session_dispatch_json(session, command.as_ptr());
        assert!(!payload.is_null());
        let text = unsafe { CStr::from_ptr(payload) }
            .to_str()
            .expect("utf8 payload")
            .to_string();
        unsafe { flowjoish_string_free(payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let parsed = JsonValue::parse(&text).expect("json payload");
        assert_eq!(
            parsed.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );
    }

    #[test]
    fn ffi_undo_and_redo_round_trip() {
        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let command = CString::new(
            JsonValue::object([
                ("kind", JsonValue::String("rectangle_gate".to_string())),
                ("sample_id", JsonValue::String("desktop-demo".to_string())),
                (
                    "population_id",
                    JsonValue::String("lymphocytes".to_string()),
                ),
                ("parent_population", JsonValue::Null),
                ("x_channel", JsonValue::String("FSC-A".to_string())),
                ("y_channel", JsonValue::String("SSC-A".to_string())),
                ("x_min", JsonValue::Number(0.0)),
                ("x_max", JsonValue::Number(35.0)),
                ("y_min", JsonValue::Number(0.0)),
                ("y_max", JsonValue::Number(35.0)),
            ])
            .stringify_canonical(),
        )
        .expect("command json");

        let dispatch_payload = flowjoish_desktop_session_dispatch_json(session, command.as_ptr());
        unsafe { flowjoish_string_free(dispatch_payload) };

        let undo_payload = flowjoish_desktop_session_undo(session);
        assert!(!undo_payload.is_null());
        let undo_text = unsafe { CStr::from_ptr(undo_payload) }
            .to_str()
            .expect("undo payload")
            .to_string();
        unsafe { flowjoish_string_free(undo_payload) };

        let redo_payload = flowjoish_desktop_session_redo(session);
        assert!(!redo_payload.is_null());
        let redo_text = unsafe { CStr::from_ptr(redo_payload) }
            .to_str()
            .expect("redo payload")
            .to_string();
        unsafe { flowjoish_string_free(redo_payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let undone = JsonValue::parse(&undo_text).expect("undo json");
        assert_eq!(
            undone.get("command_count").and_then(JsonValue::as_u64),
            Some(0)
        );
        let redone = JsonValue::parse(&redo_text).expect("redo json");
        assert_eq!(
            redone.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );
    }

    #[test]
    fn session_imports_multiple_fcs_files_and_tracks_sample_specific_history() {
        let alpha_path = write_temp_test_fcs(
            "alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![10.0, 10.0, 1.0, 9.0], vec![25.0, 20.0, 5.0, 8.0]],
                Some(("$CYT", "BD LSRFortessa")),
            ),
        );
        let beta_path = write_temp_test_fcs(
            "beta",
            build_test_fcs(
                vec!["TIME", "FSC", "SSC", "FL1", "FL2"],
                vec![
                    vec![1.0, 10.0, 11.0, 100.0, 150.0],
                    vec![2.0, 20.0, 21.0, 200.0, 250.0],
                ],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            imported
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("alpha")
        );
        assert_eq!(
            imported
                .get("samples")
                .and_then(JsonValue::as_array)
                .map(|samples| samples.len()),
            Some(2)
        );
        assert_eq!(
            imported
                .get("sample")
                .and_then(|sample| sample.get("acquisition"))
                .and_then(|acquisition| acquisition.get("cytometer"))
                .and_then(JsonValue::as_str),
            Some("BD LSRFortessa")
        );

        let command = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("alpha".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&command);
        assert_eq!(
            gated.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );

        let beta_snapshot = session.select_sample("beta");
        assert_eq!(
            beta_snapshot
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("beta")
        );
        assert_eq!(
            beta_snapshot
                .get("command_count")
                .and_then(JsonValue::as_u64),
            Some(0)
        );
        let beta_plots = beta_snapshot
            .get("plots")
            .and_then(JsonValue::as_array)
            .expect("beta plots");
        assert_eq!(
            beta_plots
                .get(0)
                .and_then(|plot| plot.get("title"))
                .and_then(JsonValue::as_str),
            Some("FSC vs SSC")
        );
        assert_eq!(
            beta_plots
                .get(1)
                .and_then(|plot| plot.get("title"))
                .and_then(JsonValue::as_str),
            Some("FL1 vs FL2")
        );
        assert_eq!(beta_plots.len(), 3);
        assert_eq!(
            beta_plots
                .get(2)
                .and_then(|plot| plot.get("kind"))
                .and_then(JsonValue::as_str),
            Some("histogram")
        );
        assert_eq!(
            beta_plots
                .get(2)
                .and_then(|plot| plot.get("title"))
                .and_then(JsonValue::as_str),
            Some("FL1 histogram")
        );

        let alpha_snapshot = session.select_sample("alpha");
        assert_eq!(
            alpha_snapshot
                .get("command_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
    }

    #[test]
    fn session_imports_chained_fcs_data_sets_as_separate_samples() {
        let sample_path = write_temp_test_fcs("multi-dataset", build_chained_test_fcs());
        let workspace_path = temp_workspace_path("multi-dataset-round-trip");
        let bundle_path = temp_bundle_path("multi-dataset-bundle");

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let samples = imported
            .get("samples")
            .and_then(JsonValue::as_array)
            .expect("samples");
        assert_eq!(samples.len(), 2);
        assert_eq!(
            samples
                .first()
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("multi-dataset-data-set-1")
        );
        assert_eq!(
            samples
                .first()
                .and_then(|sample| sample.get("source_data_set_index"))
                .and_then(JsonValue::as_u64),
            Some(0)
        );
        assert_eq!(
            samples
                .get(1)
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("multi-dataset-data-set-2")
        );
        assert_eq!(
            samples
                .get(1)
                .and_then(|sample| sample.get("source_data_set_index"))
                .and_then(JsonValue::as_u64),
            Some(1)
        );

        let second_snapshot = session.select_sample("multi-dataset-data-set-2");
        assert_eq!(
            second_snapshot
                .get("sample")
                .and_then(|sample| sample.get("acquisition"))
                .and_then(|acquisition| acquisition.get("file_name"))
                .and_then(JsonValue::as_str),
            Some("second.fcs")
        );

        let saved = session.save_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            saved.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let manifest = fs::read_to_string(&workspace_path).expect("workspace manifest");
        assert!(manifest.contains("\"source_data_set_index\":1"));

        let mut reopened = DesktopSession::new().expect("session");
        let loaded = reopened.load_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("multi-dataset-data-set-2")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("source_data_set_index"))
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("acquisition"))
                .and_then(|acquisition| acquisition.get("file_name"))
                .and_then(JsonValue::as_str),
            Some("second.fcs")
        );

        let saved_bundle = session.save_workspace_bundle(bundle_path.to_string_lossy().as_ref());
        assert_eq!(
            saved_bundle.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let bundle_manifest =
            fs::read_to_string(bundle_path.join("workspace.parallax.json")).expect("manifest");
        assert!(bundle_manifest.contains("\"source_data_set_index\":1"));
        assert_eq!(
            bundle_manifest
                .matches("\"source_path\":\"samples/001-multi-dataset.fcs\"")
                .count(),
            2
        );
        assert_eq!(
            fs::read_dir(bundle_path.join("samples"))
                .expect("bundled samples")
                .count(),
            1
        );

        fs::remove_file(&sample_path).expect("remove original chained source");
        let mut bundle_reopened = DesktopSession::new().expect("session");
        let loaded_bundle =
            bundle_reopened.load_workspace_bundle(bundle_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded_bundle.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            loaded_bundle
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("multi-dataset-data-set-2")
        );
        assert_eq!(
            loaded_bundle
                .get("sample")
                .and_then(|sample| sample.get("source_data_set_index"))
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            loaded_bundle
                .get("sample")
                .and_then(|sample| sample.get("acquisition"))
                .and_then(|acquisition| acquisition.get("file_name"))
                .and_then(JsonValue::as_str),
            Some("second.fcs")
        );

        let _ = fs::remove_dir_all(bundle_path);
        let _ = fs::remove_file(sample_path);
        let _ = fs::remove_file(workspace_path);
    }

    #[test]
    fn ffi_can_select_imported_sample() {
        let alpha_path = write_temp_test_fcs(
            "ffi-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![10.0, 10.0], vec![20.0, 20.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "ffi-beta",
            build_test_fcs(
                vec!["FSC", "SSC"],
                vec![vec![1.0, 2.0], vec![3.0, 4.0]],
                None,
            ),
        );

        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let import_payload = CString::new(
            JsonValue::Array(vec![
                JsonValue::String(alpha_path.to_string_lossy().to_string()),
                JsonValue::String(beta_path.to_string_lossy().to_string()),
            ])
            .stringify_canonical(),
        )
        .expect("import payload");

        let import_result =
            super::flowjoish_desktop_session_import_fcs_json(session, import_payload.as_ptr());
        unsafe { flowjoish_string_free(import_result) };

        let sample_id = CString::new("ffi-beta").expect("sample id");
        let payload = flowjoish_desktop_session_select_sample(session, sample_id.as_ptr());
        assert!(!payload.is_null());
        let text = unsafe { CStr::from_ptr(payload) }
            .to_str()
            .expect("utf8 payload")
            .to_string();
        unsafe { flowjoish_string_free(payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);

        let parsed = JsonValue::parse(&text).expect("json payload");
        assert_eq!(
            parsed
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("ffi-beta")
        );
    }

    #[test]
    fn session_applies_compensation_and_transforms_as_explicit_analysis_actions() {
        let sample_path = write_temp_test_fcs(
            "analysis-sample",
            build_test_fcs(
                vec!["FL1", "FL2", "SSC-A"],
                vec![vec![110.0, 70.0, 10.0], vec![220.0, 140.0, 20.0]],
                Some(("$SPILLOVER", "2,FL1,FL2,1,0.2,0,1")),
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            imported
                .get("sample")
                .and_then(|sample| sample.get("compensation_qc"))
                .and_then(|qc| qc.get("status"))
                .and_then(JsonValue::as_str),
            Some("available")
        );
        assert_eq!(
            imported
                .get("sample")
                .and_then(|sample| sample.get("compensation_qc"))
                .and_then(|qc| qc.get("matched_channels"))
                .and_then(JsonValue::as_array)
                .map(|channels| channels.len()),
            Some(2)
        );

        let compensation_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("set_compensation_enabled".to_string()),
            ),
            (
                "sample_id",
                JsonValue::String("analysis-sample".to_string()),
            ),
            ("enabled", JsonValue::Bool(true)),
        ])
        .stringify_canonical();
        let compensated = session.dispatch_json(&compensation_payload);
        assert_eq!(
            compensated
                .get("sample")
                .and_then(|sample| sample.get("compensation_enabled"))
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            compensated
                .get("sample")
                .and_then(|sample| sample.get("compensation_qc"))
                .and_then(|qc| qc.get("status"))
                .and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            compensated
                .get("sample")
                .and_then(|sample| sample.get("compensation_qc"))
                .and_then(|qc| qc.get("off_diagonal_abs_max"))
                .and_then(JsonValue::as_f64),
            Some(0.2)
        );
        assert_eq!(
            compensated
                .get("analysis_action_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );

        let transform_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("set_channel_transform".to_string()),
            ),
            (
                "sample_id",
                JsonValue::String("analysis-sample".to_string()),
            ),
            ("channel", JsonValue::String("FL1".to_string())),
            (
                "transform",
                JsonValue::object([("kind", JsonValue::String("signed_log10".to_string()))]),
            ),
        ])
        .stringify_canonical();
        let transformed = session.dispatch_json(&transform_payload);
        let channel_transforms = transformed
            .get("sample")
            .and_then(|sample| sample.get("channel_transforms"))
            .and_then(JsonValue::as_array)
            .expect("channel transforms");
        assert_eq!(
            channel_transforms
                .iter()
                .find(|entry| entry.get("channel").and_then(JsonValue::as_str) == Some("FL1"))
                .and_then(|entry| entry.get("kind"))
                .and_then(JsonValue::as_str),
            Some("signed_log10")
        );
        assert_eq!(
            transformed
                .get("analysis_action_count")
                .and_then(JsonValue::as_u64),
            Some(2)
        );

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn log_amplified_channels_open_on_a_log_axis() {
        use flowjoish_core::ChannelTransform;
        use flowjoish_fcs::{FcsAmplification, FcsChannel};

        let channel = |index: usize, name: &str, decades: f64| FcsChannel {
            index,
            short_name: name.to_string(),
            long_name: None,
            bits: Some(16),
            range: Some(1024),
            amplification: Some(FcsAmplification {
                decades,
                zero_offset: 0.0,
            }),
            gain: None,
        };
        let channels = vec![
            channel(1, "FSC-H", 0.0),
            channel(2, "FL1-H", 4.0),
            channel(3, "FL1-H", 4.0),
        ];
        // Sample names are the de-duplicated names from into_sample_frame.
        let names = vec![
            "FSC-H".to_string(),
            "FL1-H".to_string(),
            "FL1-H#2".to_string(),
        ];

        let integer = super::default_display_transforms(&channels, 'I', &names);
        assert_eq!(integer.len(), 2);
        assert_eq!(integer.get("FL1-H"), Some(&ChannelTransform::SignedLog10));
        assert_eq!(integer.get("FL1-H#2"), Some(&ChannelTransform::SignedLog10));
        assert!(!integer.contains_key("FSC-H"));

        // $PnE is ignored for floating-point data, so nothing defaults to log.
        assert!(super::default_display_transforms(&channels, 'F', &names).is_empty());
    }

    #[test]
    fn gates_stay_bound_to_their_drawing_transform_and_stats_stay_linear() {
        let sample_path = write_temp_test_fcs(
            "bound-gate-sample",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "FL1"],
                vec![
                    vec![10.0, 10.0, 1.0],
                    vec![20.0, 20.0, 2.0],
                    vec![30.0, 30.0, 3.0],
                    vec![80.0, 80.0, 4.0],
                ],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        // Drawn while FSC-A/SSC-A are linear: selects FSC 10, 20, 30.
        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("bound-gate-sample".to_string()),
            ),
            ("population_id", JsonValue::String("small".to_string())),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(35.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(35.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&gate);
        assert_eq!(
            gated.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let matched = |snapshot: &JsonValue| {
            snapshot
                .get("population_stats")
                .and_then(|value| value.get("small"))
                .and_then(|value| value.get("matched_events"))
                .and_then(JsonValue::as_u64)
        };
        assert_eq!(matched(&gated), Some(3));

        let transform_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("set_channel_transform".to_string()),
            ),
            (
                "sample_id",
                JsonValue::String("bound-gate-sample".to_string()),
            ),
            ("channel", JsonValue::String("FSC-A".to_string())),
            (
                "transform",
                JsonValue::object([("kind", JsonValue::String("signed_log10".to_string()))]),
            ),
        ])
        .stringify_canonical();
        let transformed = session.dispatch_json(&transform_payload);
        assert_eq!(
            transformed.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        // Previously the [0, 35] bounds were reinterpreted in log space and
        // selected all four events.
        assert_eq!(matched(&transformed), Some(3));

        // The overlay is re-expressed in the new display space for drawing.
        let overlay = transformed
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| {
                plots.iter().find_map(|plot| {
                    plot.get("gate_overlays")
                        .and_then(JsonValue::as_array)
                        .and_then(|overlays| {
                            overlays.iter().find(|overlay| {
                                overlay.get("population_id").and_then(JsonValue::as_str)
                                    == Some("small")
                            })
                        })
                })
            })
            .expect("overlay for bound gate");
        let xs = overlay
            .get("vertices")
            .and_then(JsonValue::as_array)
            .expect("vertices")
            .iter()
            .map(|vertex| vertex.get("x").and_then(JsonValue::as_f64).expect("x"))
            .collect::<Vec<_>>();
        let x_max = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let x_min = xs.iter().copied().fold(f64::INFINITY, f64::min);
        assert!((x_max - 36.0f64.log10()).abs() < 1e-9, "x_max {x_max}");
        assert!(x_min.abs() < 1e-12, "x_min {x_min}");
        assert_eq!(
            overlay
                .get("x_transform")
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str),
            Some("linear")
        );

        // Statistics are reported on the linear (compensated) scale.
        let fsc_median = transformed
            .get("population_stats")
            .and_then(|value| value.get("small"))
            .and_then(|value| value.get("channel_stats"))
            .and_then(JsonValue::as_array)
            .and_then(|channels| {
                channels
                    .iter()
                    .find(|entry| entry.get("channel").and_then(JsonValue::as_str) == Some("FSC-A"))
            })
            .and_then(|entry| entry.get("median"))
            .and_then(JsonValue::as_f64);
        assert_eq!(fsc_median, Some(20.0));

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn session_applies_manual_compensation_override_and_reports_qc_source() {
        let sample_path = write_temp_test_fcs(
            "override-comp-sample",
            build_test_fcs(
                vec!["FL1", "FL2", "SSC-A"],
                vec![vec![110.0, 70.0, 10.0], vec![220.0, 140.0, 20.0]],
                Some(("$SPILLOVER", "2,FL1,FL2,1,0.2,0,1")),
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let override_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("set_compensation_override".to_string()),
            ),
            (
                "sample_id",
                JsonValue::String("override-comp-sample".to_string()),
            ),
            (
                "matrix_text",
                JsonValue::String("2,FL1,FL2,1,0.4,0,1".to_string()),
            ),
        ])
        .stringify_canonical();
        let overridden = session.dispatch_json(&override_payload);
        let overridden_sample = overridden.get("sample").expect("sample");
        let overridden_qc = overridden_sample
            .get("compensation_qc")
            .expect("compensation qc");
        assert_eq!(
            overridden_sample
                .get("compensation_override_active")
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            overridden_qc.get("source_kind").and_then(JsonValue::as_str),
            Some("override")
        );
        assert_eq!(
            overridden_qc.get("source_key").and_then(JsonValue::as_str),
            Some("override")
        );
        assert_eq!(
            overridden_qc
                .get("off_diagonal_abs_max")
                .and_then(JsonValue::as_f64),
            Some(0.4)
        );

        let enable_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("set_compensation_enabled".to_string()),
            ),
            (
                "sample_id",
                JsonValue::String("override-comp-sample".to_string()),
            ),
            ("enabled", JsonValue::Bool(true)),
        ])
        .stringify_canonical();
        let enabled = session.dispatch_json(&enable_payload);
        assert_eq!(
            enabled
                .get("sample")
                .and_then(|sample| sample.get("compensation_qc"))
                .and_then(|qc| qc.get("status"))
                .and_then(JsonValue::as_str),
            Some("ready")
        );

        let clear_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("clear_compensation_override".to_string()),
            ),
            (
                "sample_id",
                JsonValue::String("override-comp-sample".to_string()),
            ),
        ])
        .stringify_canonical();
        let cleared = session.dispatch_json(&clear_payload);
        let cleared_sample = cleared.get("sample").expect("sample");
        let cleared_qc = cleared_sample
            .get("compensation_qc")
            .expect("compensation qc");
        assert_eq!(
            cleared_sample
                .get("compensation_override_active")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            cleared_qc.get("source_kind").and_then(JsonValue::as_str),
            Some("parsed")
        );
        assert_eq!(
            cleared_qc
                .get("off_diagonal_abs_max")
                .and_then(JsonValue::as_f64),
            Some(0.2)
        );
        assert_eq!(
            cleared
                .get("analysis_action_count")
                .and_then(JsonValue::as_u64),
            Some(3)
        );

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn compensation_qc_reports_missing_matrix_channels() {
        let sample_path = write_temp_test_fcs(
            "missing-comp-channel",
            build_test_fcs(
                vec!["FL1", "SSC-A"],
                vec![vec![110.0, 10.0], vec![220.0, 20.0]],
                Some(("$SPILLOVER", "2,FL1,FL2,1,0.2,0,1")),
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        let qc = imported
            .get("sample")
            .and_then(|sample| sample.get("compensation_qc"))
            .expect("compensation qc");
        assert_eq!(
            qc.get("status").and_then(JsonValue::as_str),
            Some("warning")
        );
        assert_eq!(
            qc.get("missing_channels")
                .and_then(JsonValue::as_array)
                .and_then(|channels| channels.first())
                .and_then(JsonValue::as_str),
            Some("FL2")
        );
        assert!(
            qc.get("warnings")
                .and_then(JsonValue::as_array)
                .is_some_and(|warnings| !warnings.is_empty())
        );

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn assay_workflows_are_derived_from_sample_channels() {
        let sample_path = write_temp_test_fcs(
            "assay-workflow-sample",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "Annexin V", "7-AAD", "CD3", "CD4", "TMRE"],
                vec![vec![10.0, 12.0, 1.0, 0.2, 8.0, 7.0, 120.0]],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        let workflows = imported
            .get("sample")
            .and_then(|sample| sample.get("assay_workflows"))
            .and_then(JsonValue::as_array)
            .expect("assay workflows");

        let apoptosis = workflows
            .iter()
            .find(|workflow| {
                workflow.get("id").and_then(JsonValue::as_str) == Some("apoptosis-annexin")
            })
            .expect("apoptosis workflow");
        assert_eq!(
            apoptosis.get("status").and_then(JsonValue::as_str),
            Some("compatible")
        );
        assert!(
            apoptosis
                .get("matched_channels")
                .and_then(JsonValue::as_array)
                .is_some_and(|channels| channels.len() == 2)
        );

        let immunophenotyping = workflows
            .iter()
            .find(|workflow| {
                workflow.get("id").and_then(JsonValue::as_str) == Some("immunophenotyping")
            })
            .expect("immunophenotyping workflow");
        assert_eq!(
            immunophenotyping.get("status").and_then(JsonValue::as_str),
            Some("compatible")
        );

        let dna_damage = workflows
            .iter()
            .find(|workflow| {
                workflow.get("id").and_then(JsonValue::as_str) == Some("dna-damage-h2ax")
            })
            .expect("dna damage workflow");
        assert_eq!(
            dna_damage.get("status").and_then(JsonValue::as_str),
            Some("missing")
        );

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn assay_workflow_readiness_summarizes_batch_compatibility() {
        let compatible_path = write_temp_test_fcs(
            "assay-ready-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "Annexin V", "7-AAD", "CD3", "CD4"],
                vec![vec![10.0, 12.0, 1.0, 0.2, 8.0, 7.0]],
                None,
            ),
        );
        let partial_path = write_temp_test_fcs(
            "assay-ready-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "Annexin V", "CD3"],
                vec![vec![11.0, 13.0, 1.2, 6.0]],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(compatible_path.to_string_lossy().to_string()),
            JsonValue::String(partial_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        let readiness = imported
            .get("assay_workflow_readiness")
            .and_then(JsonValue::as_array)
            .expect("assay workflow readiness");
        let apoptosis = readiness
            .iter()
            .find(|workflow| {
                workflow.get("id").and_then(JsonValue::as_str) == Some("apoptosis-annexin")
            })
            .expect("apoptosis readiness");
        assert_eq!(
            apoptosis.get("status").and_then(JsonValue::as_str),
            Some("partial")
        );
        assert_eq!(
            apoptosis
                .get("compatible_sample_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            apoptosis
                .get("partial_sample_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            apoptosis
                .get("missing_sample_count")
                .and_then(JsonValue::as_u64),
            Some(0)
        );

        let immunophenotyping = readiness
            .iter()
            .find(|workflow| {
                workflow.get("id").and_then(JsonValue::as_str) == Some("immunophenotyping")
            })
            .expect("immunophenotyping readiness");
        assert_eq!(
            immunophenotyping.get("status").and_then(JsonValue::as_str),
            Some("partial")
        );

        let _ = fs::remove_file(compatible_path);
        let _ = fs::remove_file(partial_path);
    }

    #[test]
    fn session_replays_plot_view_actions_and_falls_back_when_population_disappears() {
        let sample_path = write_temp_test_fcs(
            "view-sample",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![
                    vec![10.0, 10.0, 1.0, 9.0],
                    vec![25.0, 20.0, 5.0, 8.0],
                    vec![100.0, 100.0, 2.0, 3.0],
                ],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let auto_x_max = imported
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| plots.first())
            .and_then(|plot| plot.get("x_range"))
            .and_then(|range| range.get("max"))
            .and_then(JsonValue::as_f64)
            .expect("auto x max");

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("view-sample".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(40.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(40.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&gate);
        let comparison_hash_after_gate = gated
            .get("comparison_state_hash")
            .and_then(JsonValue::as_str)
            .expect("comparison hash after gate")
            .to_string();

        let focus_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("focus_plot_population".to_string()),
            ),
            ("sample_id", JsonValue::String("view-sample".to_string())),
            ("plot_id", JsonValue::String("plot_fsc_a_ssc_a".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("padding_fraction", JsonValue::Number(0.08)),
        ])
        .stringify_canonical();
        let focused = session.dispatch_json(&focus_payload);
        assert_eq!(
            focused
                .get("comparison_state_hash")
                .and_then(JsonValue::as_str),
            Some(comparison_hash_after_gate.as_str())
        );
        assert_eq!(
            focused
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("view_summary"))
                .and_then(JsonValue::as_str),
            Some("Focused on lymphocytes")
        );
        let focused_x_max = focused
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| plots.first())
            .and_then(|plot| plot.get("x_range"))
            .and_then(|range| range.get("max"))
            .and_then(JsonValue::as_f64)
            .expect("focused x max");
        assert!(focused_x_max < auto_x_max);

        let after_undo = session.undo();
        assert_eq!(
            after_undo.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            after_undo
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("view_summary"))
                .and_then(JsonValue::as_str),
            Some("Auto extents (lymphocytes unavailable)")
        );

        let zoom_payload = JsonValue::object([
            ("kind", JsonValue::String("scale_plot_view".to_string())),
            ("sample_id", JsonValue::String("view-sample".to_string())),
            ("plot_id", JsonValue::String("plot_fsc_a_ssc_a".to_string())),
            ("factor", JsonValue::Number(1.4)),
        ])
        .stringify_canonical();
        let zoomed = session.dispatch_json(&zoom_payload);
        assert_eq!(
            zoomed
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("view_summary"))
                .and_then(JsonValue::as_str),
            Some("Zoomed out (1.40x)")
        );
        let zoomed_x_min = zoomed
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| plots.first())
            .and_then(|plot| plot.get("x_range"))
            .and_then(|range| range.get("min"))
            .and_then(JsonValue::as_f64)
            .expect("zoomed x min");
        let zoomed_y_min = zoomed
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| plots.first())
            .and_then(|plot| plot.get("y_range"))
            .and_then(|range| range.get("min"))
            .and_then(JsonValue::as_f64)
            .expect("zoomed y min");

        let pan_payload = JsonValue::object([
            ("kind", JsonValue::String("pan_plot_view".to_string())),
            ("sample_id", JsonValue::String("view-sample".to_string())),
            ("plot_id", JsonValue::String("plot_fsc_a_ssc_a".to_string())),
            ("x_delta", JsonValue::Number(2.5)),
            ("y_delta", JsonValue::Number(-1.25)),
        ])
        .stringify_canonical();
        let panned = session.dispatch_json(&pan_payload);
        assert_eq!(
            panned
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("view_summary"))
                .and_then(JsonValue::as_str),
            Some("Panned view")
        );
        assert_eq!(
            panned
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("x_range"))
                .and_then(|range| range.get("min"))
                .and_then(JsonValue::as_f64),
            Some(zoomed_x_min + 2.5)
        );
        assert_eq!(
            panned
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("y_range"))
                .and_then(|range| range.get("min"))
                .and_then(JsonValue::as_f64),
            Some(zoomed_y_min - 1.25)
        );

        let manual_range_payload = JsonValue::object([
            ("kind", JsonValue::String("set_plot_view_range".to_string())),
            ("sample_id", JsonValue::String("view-sample".to_string())),
            ("plot_id", JsonValue::String("plot_fsc_a_ssc_a".to_string())),
            ("x_min", JsonValue::Number(5.0)),
            ("x_max", JsonValue::Number(55.0)),
            ("y_min", JsonValue::Number(7.0)),
            ("y_max", JsonValue::Number(77.0)),
        ])
        .stringify_canonical();
        let manual = session.dispatch_json(&manual_range_payload);
        assert_eq!(
            manual
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("view_summary"))
                .and_then(JsonValue::as_str),
            Some("Manual view range")
        );
        assert_eq!(
            manual
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("x_range"))
                .and_then(|range| range.get("min"))
                .and_then(JsonValue::as_f64),
            Some(5.0)
        );
        assert_eq!(
            manual
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("y_range"))
                .and_then(|range| range.get("max"))
                .and_then(JsonValue::as_f64),
            Some(77.0)
        );

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn comparison_state_hash_tracks_raw_data_and_compensation() {
        let sample_path = write_temp_test_fcs(
            "identity-sample",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "FL1", "FL2"],
                vec![vec![10.0, 10.0, 100.0, 150.0]],
                None,
            ),
        );
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();

        let mut first_session = DesktopSession::new().expect("session");
        let first = first_session.import_fcs_json(&import_payload);
        let first_hash = first
            .get("comparison_state_hash")
            .and_then(JsonValue::as_str)
            .expect("first comparison hash")
            .to_string();

        fs::write(
            &sample_path,
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "FL1", "FL2"],
                vec![vec![20.0, 10.0, 100.0, 150.0]],
                None,
            ),
        )
        .expect("rewrite sample data");
        let mut data_changed_session = DesktopSession::new().expect("session");
        let data_changed = data_changed_session.import_fcs_json(&import_payload);
        let data_changed_hash = data_changed
            .get("comparison_state_hash")
            .and_then(JsonValue::as_str)
            .expect("data-changed comparison hash");
        assert_ne!(first_hash, data_changed_hash);

        fs::write(
            &sample_path,
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "FL1", "FL2"],
                vec![vec![10.0, 10.0, 100.0, 150.0]],
                Some(("$SPILLOVER", "2,FL1,FL2,1,0.2,0,1")),
            ),
        )
        .expect("rewrite compensation metadata");
        let mut compensation_changed_session = DesktopSession::new().expect("session");
        let compensation_changed = compensation_changed_session.import_fcs_json(&import_payload);
        let compensation_changed_hash = compensation_changed
            .get("comparison_state_hash")
            .and_then(JsonValue::as_str)
            .expect("compensation-changed comparison hash");
        assert_ne!(first_hash, compensation_changed_hash);

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn scatter_snapshots_are_bounded_and_use_population_index_sets() {
        let rows = (0..(SCATTER_POINT_LIMIT + 10))
            .map(|index| vec![index as f64, (index % 100) as f64])
            .collect::<Vec<_>>();
        let sample_path = write_temp_test_fcs(
            "bounded-scatter",
            build_test_fcs(vec!["FSC-A", "SSC-A"], rows, None),
        );
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();

        let mut session = DesktopSession::new().expect("session");
        let imported = session.import_fcs_json(&import_payload);
        let plot = imported
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| plots.first())
            .expect("scatter plot");
        assert_eq!(
            plot.get("total_event_count").and_then(JsonValue::as_u64),
            Some((SCATTER_POINT_LIMIT + 10) as u64)
        );
        assert!(
            plot.get("rendered_event_count")
                .and_then(JsonValue::as_u64)
                .is_some_and(|count| count == SCATTER_POINT_LIMIT as u64)
        );
        assert_eq!(
            plot.get("decimated").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            plot.get("point_columns")
                .and_then(|columns| columns.get("event_indices"))
                .and_then(JsonValue::as_array)
                .and_then(|indices| indices.first())
                .and_then(JsonValue::as_u64),
            Some(0)
        );
        let density_grid = plot.get("density_grid").expect("density grid");
        assert_eq!(
            density_grid.get("x_bins").and_then(JsonValue::as_u64),
            Some(SCATTER_DENSITY_BIN_COUNT as u64)
        );
        assert_eq!(
            density_grid.get("y_bins").and_then(JsonValue::as_u64),
            Some(SCATTER_DENSITY_BIN_COUNT as u64)
        );
        assert_eq!(
            density_grid
                .get("source_event_count")
                .and_then(JsonValue::as_u64),
            Some(SCATTER_POINT_LIMIT as u64)
        );
        assert_eq!(
            density_grid.get("sampled").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert!(
            density_grid
                .get("cells")
                .and_then(JsonValue::as_array)
                .is_some_and(|cells| !cells.is_empty()
                    && cells.len() <= SCATTER_DENSITY_BIN_COUNT * SCATTER_DENSITY_BIN_COUNT)
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("bounded-scatter".to_string()),
            ),
            (
                "population_id",
                JsonValue::String("early-events".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(200.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(100.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&gate);
        let gated_plot = gated
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| plots.first())
            .expect("gated scatter plot");
        assert!(gated_plot.get("all_points").is_none());
        assert!(gated_plot.get("population_points").is_none());
        let sampled_population_indices = gated_plot
            .get("population_event_indices")
            .and_then(|value| value.get("early-events"))
            .and_then(JsonValue::as_array)
            .expect("sampled population indices");
        assert!(!sampled_population_indices.is_empty());
        let gate_overlays = gated_plot
            .get("gate_overlays")
            .and_then(JsonValue::as_array)
            .expect("gate overlays");
        assert_eq!(gate_overlays.len(), 1);
        assert_eq!(
            gate_overlays[0].get("kind").and_then(JsonValue::as_str),
            Some("rectangle")
        );
        assert_eq!(
            gate_overlays[0]
                .get("population_id")
                .and_then(JsonValue::as_str),
            Some("early-events")
        );
        assert_eq!(
            gate_overlays[0]
                .get("vertices")
                .and_then(JsonValue::as_array)
                .map(|vertices| vertices.len()),
            Some(5)
        );

        let _ = fs::remove_file(sample_path);
    }

    #[test]
    fn session_save_and_load_workspace_round_trips_sample_state() {
        let alpha_path = write_temp_test_fcs(
            "save-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![10.0, 10.0, 1.0, 9.0], vec![25.0, 20.0, 5.0, 8.0]],
                Some(("$CYT", "BD FACSymphony")),
            ),
        );
        let beta_path = write_temp_test_fcs(
            "save-beta",
            build_test_fcs_with_extra_metadata(
                vec!["FSC", "SSC", "FL1", "FL2"],
                vec![
                    vec![11.0, 12.0, 100.0, 150.0],
                    vec![21.0, 22.0, 200.0, 250.0],
                ],
                vec![("$SPILLOVER", "2,FL1,FL2,1,0.2,0,1"), ("$CYT", "Aurora")],
            ),
        );
        let workspace_path = temp_workspace_path("round-trip");

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let alpha_gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("save-alpha".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&alpha_gate);

        let _ = session.select_sample("save-beta");
        let beta_gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("save-beta".to_string())),
            ("population_id", JsonValue::String("beta_gate".to_string())),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC".to_string())),
            ("y_channel", JsonValue::String("SSC".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(40.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(40.0)),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&beta_gate);
        let compensation_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("set_compensation_enabled".to_string()),
            ),
            ("sample_id", JsonValue::String("save-beta".to_string())),
            ("enabled", JsonValue::Bool(true)),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&compensation_payload);
        let transform_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("set_channel_transform".to_string()),
            ),
            ("sample_id", JsonValue::String("save-beta".to_string())),
            ("channel", JsonValue::String("FL1".to_string())),
            (
                "transform",
                JsonValue::object([("kind", JsonValue::String("signed_log10".to_string()))]),
            ),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&transform_payload);
        let view_payload = JsonValue::object([
            ("kind", JsonValue::String("scale_plot_view".to_string())),
            ("sample_id", JsonValue::String("save-beta".to_string())),
            ("plot_id", JsonValue::String("plot_fsc_ssc".to_string())),
            ("factor", JsonValue::Number(0.7)),
        ])
        .stringify_canonical();
        let viewed = session.dispatch_json(&view_payload);
        let _ = session.set_sample_group_label("save-alpha", "Control");
        let _ = session.set_sample_group_label("save-beta", "Treated");
        let metadata_payload = JsonValue::object([
            ("treatment", JsonValue::String("Drug A".to_string())),
            ("timepoint", JsonValue::String("24h".to_string())),
            ("donor", JsonValue::String("D-17".to_string())),
            ("replicate", JsonValue::String("2".to_string())),
            ("plate", JsonValue::String("Plate 1".to_string())),
            ("well", JsonValue::String("B03".to_string())),
            ("control_role", JsonValue::String("treated".to_string())),
            ("operator", JsonValue::String("Core Tech".to_string())),
            ("cytometer", JsonValue::String("Aurora".to_string())),
            ("panel", JsonValue::String("T cell activation".to_string())),
        ])
        .stringify_canonical();
        let _ = session.set_sample_metadata_from_json("save-beta", &metadata_payload);
        let derived_metric_payload = JsonValue::object([
            ("kind", JsonValue::String("mean_ratio".to_string())),
            ("numerator_channel", JsonValue::String("FL2".to_string())),
            ("denominator_channel", JsonValue::String("FL1".to_string())),
        ])
        .stringify_canonical();
        let derived_metric = session.set_derived_metric_from_json(&derived_metric_payload);
        assert_eq!(
            derived_metric.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            viewed
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("view_summary"))
                .and_then(JsonValue::as_str),
            Some("Zoomed in (0.70x)")
        );
        let beta_after_undo = session.undo();
        assert_eq!(
            beta_after_undo.get("can_redo").and_then(JsonValue::as_bool),
            Some(true)
        );

        let saved = session.save_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            saved.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let mut reopened = DesktopSession::new().expect("session");
        let loaded = reopened.load_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("save-beta")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("group_label"))
                .and_then(JsonValue::as_str),
            Some("Treated")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("metadata"))
                .and_then(|metadata| metadata.get("treatment"))
                .and_then(JsonValue::as_str),
            Some("Drug A")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("metadata"))
                .and_then(|metadata| metadata.get("well"))
                .and_then(JsonValue::as_str),
            Some("B03")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("metadata"))
                .and_then(|metadata| metadata.get("panel"))
                .and_then(JsonValue::as_str),
            Some("T cell activation")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("acquisition"))
                .and_then(|acquisition| acquisition.get("cytometer"))
                .and_then(JsonValue::as_str),
            Some("Aurora")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("compensation_enabled"))
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|metric| metric.get("kind"))
                .and_then(JsonValue::as_str),
            Some("mean_ratio")
        );
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|metric| metric.get("numerator_channel"))
                .and_then(JsonValue::as_str),
            Some("FL2")
        );
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|metric| metric.get("denominator_channel"))
                .and_then(JsonValue::as_str),
            Some("FL1")
        );
        assert_eq!(
            loaded
                .get("plots")
                .and_then(JsonValue::as_array)
                .and_then(|plots| plots.first())
                .and_then(|plot| plot.get("view_summary"))
                .and_then(JsonValue::as_str),
            Some("Zoomed in (0.70x)")
        );
        assert_eq!(
            loaded.get("command_count").and_then(JsonValue::as_u64),
            Some(0)
        );
        assert_eq!(
            loaded.get("can_redo").and_then(JsonValue::as_bool),
            Some(true)
        );

        let alpha_snapshot = reopened.select_sample("save-alpha");
        assert_eq!(
            alpha_snapshot
                .get("command_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            alpha_snapshot
                .get("sample")
                .and_then(|sample| sample.get("group_label"))
                .and_then(JsonValue::as_str),
            Some("Control")
        );
        let beta_snapshot = reopened.select_sample("save-beta");
        assert_eq!(
            beta_snapshot.get("can_redo").and_then(JsonValue::as_bool),
            Some(true)
        );
        let redone = reopened.redo();
        assert_eq!(
            redone.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(workspace_path);
    }

    #[test]
    fn session_save_and_load_workspace_bundle_copies_fcs_sources() {
        let sample_path = write_temp_test_fcs(
            "bundle-sample",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![10.0, 10.0, 1.0, 9.0], vec![25.0, 20.0, 5.0, 8.0]],
                Some(("$CYT", "BD FACSymphony")),
            ),
        );
        let bundle_path = temp_bundle_path("portable");

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("bundle-sample".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&gate);
        assert_eq!(
            gated.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let saved = session.save_workspace_bundle(bundle_path.to_string_lossy().as_ref());
        assert_eq!(
            saved.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let manifest_path = bundle_path.join("workspace.parallax.json");
        let manifest = fs::read_to_string(&manifest_path).expect("bundle manifest");
        assert!(
            manifest.contains("\"source_path\":\"samples/001-bundle-sample.fcs\""),
            "manifest should use a relative bundled source path: {manifest}"
        );
        assert!(
            manifest.contains("\"integrity\""),
            "manifest should include sample integrity metadata: {manifest}"
        );
        assert!(
            manifest.contains("\"source_stable_hash\""),
            "bundle manifest should include copied-source byte hash: {manifest}"
        );
        assert!(
            manifest.contains("\"acquisition_hash\""),
            "bundle manifest should include parsed acquisition metadata hash: {manifest}"
        );
        let bundled_sample_path = bundle_path.join("samples/001-bundle-sample.fcs");
        assert!(bundled_sample_path.exists());

        fs::remove_file(&sample_path).expect("remove original source");
        let mut reopened = DesktopSession::new().expect("session");
        let loaded = reopened.load_workspace_bundle(bundle_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("bundle-sample")
        );
        assert_eq!(
            loaded
                .get("sample")
                .and_then(|sample| sample.get("acquisition"))
                .and_then(|acquisition| acquisition.get("cytometer"))
                .and_then(JsonValue::as_str),
            Some("BD FACSymphony")
        );
        assert_eq!(
            loaded.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            loaded
                .get("population_stats")
                .and_then(|stats| stats.get("lymphocytes"))
                .and_then(|stats| stats.get("matched_events"))
                .and_then(JsonValue::as_u64),
            Some(2)
        );

        fs::write(
            &bundled_sample_path,
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![99.0, 10.0, 1.0, 9.0], vec![25.0, 20.0, 5.0, 8.0]],
                None,
            ),
        )
        .expect("tamper bundled sample");
        let mut tampered = DesktopSession::new().expect("session");
        let tampered_load = tampered.load_workspace_bundle(bundle_path.to_string_lossy().as_ref());
        assert_eq!(
            tampered_load.get("status").and_then(JsonValue::as_str),
            Some("error")
        );
        assert!(
            tampered_load
                .get("message")
                .and_then(JsonValue::as_str)
                .is_some_and(|message| message.contains("source hash changed")
                    || message.contains("source byte count changed")),
            "tampered bundle should fail integrity validation: {tampered_load:?}"
        );

        let _ = fs::remove_dir_all(bundle_path);
    }

    #[test]
    fn ffi_can_save_and_load_workspace() {
        let workspace_path = temp_workspace_path("ffi-workspace");
        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let save_path =
            CString::new(workspace_path.to_string_lossy().to_string()).expect("workspace path");
        let save_payload = flowjoish_desktop_session_save_workspace(session, save_path.as_ptr());
        unsafe { flowjoish_string_free(save_payload) };

        let load_payload = flowjoish_desktop_session_load_workspace(session, save_path.as_ptr());
        assert!(!load_payload.is_null());
        let text = unsafe { CStr::from_ptr(load_payload) }
            .to_str()
            .expect("utf8 payload")
            .to_string();
        unsafe { flowjoish_string_free(load_payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let _ = fs::remove_file(workspace_path);

        let parsed = JsonValue::parse(&text).expect("json payload");
        assert_eq!(
            parsed.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            parsed
                .get("sample")
                .and_then(|sample| sample.get("id"))
                .and_then(JsonValue::as_str),
            Some("desktop-demo")
        );
    }

    #[test]
    fn snapshot_includes_population_stats_for_selected_sample() {
        let mut session = DesktopSession::new().expect("session");
        let command = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(35.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(35.0)),
        ])
        .stringify_canonical();

        let snapshot = session.dispatch_json(&command);
        let stats = snapshot
            .get("population_stats")
            .and_then(|value| value.get("lymphocytes"))
            .expect("population stats");
        assert_eq!(
            stats.get("matched_events").and_then(JsonValue::as_u64),
            Some(3)
        );
        assert_eq!(
            stats.get("parent_events").and_then(JsonValue::as_u64),
            Some(4)
        );
        assert_eq!(
            stats
                .get("channel_stats")
                .and_then(JsonValue::as_array)
                .map(|values| values.len()),
            Some(4)
        );
        let first_channel = stats
            .get("channel_stats")
            .and_then(JsonValue::as_array)
            .and_then(|values| values.first())
            .expect("first channel stats");
        assert!(
            first_channel
                .get("geometric_mean")
                .and_then(JsonValue::as_f64)
                .is_some()
        );
        assert!(
            first_channel
                .get("p5")
                .and_then(JsonValue::as_f64)
                .is_some()
        );
        assert!(
            first_channel
                .get("p95")
                .and_then(JsonValue::as_f64)
                .is_some()
        );
        assert!(
            first_channel
                .get("cv")
                .and_then(JsonValue::as_f64)
                .is_some()
        );
    }

    #[test]
    fn ffi_can_export_population_stats_csv() {
        let export_path = temp_stats_export_path("ffi-stats");
        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let export_path_c =
            CString::new(export_path.to_string_lossy().to_string()).expect("export path");
        let export_payload =
            flowjoish_desktop_session_export_stats_csv(session, export_path_c.as_ptr());
        assert!(!export_payload.is_null());
        unsafe { flowjoish_string_free(export_payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let exported = fs::read_to_string(&export_path).expect("read stats export");
        assert!(exported.starts_with(
            "sample_id,display_name,group_label,treatment,timepoint,donor,replicate,plate,well,control_role,operator,cytometer,panel,population_key,population_id,parent_population,matched_events,parent_events,frequency_of_all,frequency_of_parent,channel,mean,median,geometric_mean,p5,p95,cv\n"
        ));
        assert!(exported.contains("desktop-demo,Demo Sample,Ungrouped"));
        assert!(exported.contains(",__all__,All Events,"));
        assert!(exported.contains(",FSC-A,"));

        let _ = fs::remove_file(export_path);
    }

    #[test]
    fn session_applies_active_template_to_other_samples() {
        let alpha_path = write_temp_test_fcs(
            "batch-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![10.0, 10.0, 1.0, 9.0], vec![25.0, 20.0, 5.0, 8.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "batch-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![12.0, 11.0, 2.0, 8.5], vec![24.0, 19.0, 4.5, 7.5]],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("batch-alpha".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&gate);
        let readiness = gated
            .get("gate_template_readiness")
            .expect("gate template readiness");
        assert_eq!(
            readiness.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            readiness
                .get("compatible_target_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );

        let applied = session.apply_active_template_to_other_samples();
        assert_eq!(
            applied.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let beta_snapshot = session.select_sample("batch-beta");
        assert_eq!(
            beta_snapshot
                .get("command_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert!(
            beta_snapshot
                .get("population_stats")
                .and_then(|value| value.get("lymphocytes"))
                .is_some()
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
    }

    #[test]
    fn session_saves_and_loads_named_gate_templates() {
        let alpha_path = write_temp_test_fcs(
            "named-template-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![10.0, 10.0, 1.0], vec![25.0, 20.0, 5.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "named-template-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![12.0, 11.0, 2.0], vec![24.0, 19.0, 4.5]],
                None,
            ),
        );
        let template_path = temp_gate_template_path("named-template");

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("named-template-alpha".to_string()),
            ),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        assert_eq!(
            session
                .dispatch_json(&gate)
                .get("status")
                .and_then(JsonValue::as_str),
            Some("ready")
        );

        let saved = session.save_active_gate_template(template_path.to_string_lossy().as_ref());
        assert_eq!(
            saved.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let template_json =
            JsonValue::parse(&fs::read_to_string(&template_path).expect("template file"))
                .expect("template json");
        assert_eq!(
            template_json.get("kind").and_then(JsonValue::as_str),
            Some("parallax_gate_template")
        );
        assert_eq!(
            template_json
                .get("source_sample_id")
                .and_then(JsonValue::as_str),
            Some("named-template-alpha")
        );
        assert_eq!(
            template_json
                .get("command_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );

        let beta_snapshot = session.select_sample("named-template-beta");
        assert_eq!(
            beta_snapshot
                .get("command_count")
                .and_then(JsonValue::as_u64),
            Some(0)
        );
        let loaded = session.load_gate_template(template_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            loaded.get("command_count").and_then(JsonValue::as_u64),
            Some(1)
        );
        assert!(
            loaded
                .get("population_stats")
                .and_then(|value| value.get("lymphocytes"))
                .is_some()
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(template_path);
    }

    #[test]
    fn gate_template_readiness_reports_incompatible_targets() {
        let alpha_path = write_temp_test_fcs(
            "template-ready-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![10.0, 10.0], vec![25.0, 20.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "template-ready-beta",
            build_test_fcs(
                vec!["FSC-A", "FL1"],
                vec![vec![12.0, 2.0], vec![24.0, 4.5]],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported
                .get("gate_template_readiness")
                .and_then(|readiness| readiness.get("status"))
                .and_then(JsonValue::as_str),
            Some("empty")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("template-ready-alpha".to_string()),
            ),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&gate);
        let readiness = gated
            .get("gate_template_readiness")
            .expect("gate template readiness");
        assert_eq!(
            readiness.get("status").and_then(JsonValue::as_str),
            Some("blocked")
        );
        assert_eq!(
            readiness
                .get("incompatible_target_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert!(
            readiness
                .get("samples")
                .and_then(JsonValue::as_array)
                .and_then(|samples| samples.first())
                .and_then(|sample| sample.get("message"))
                .and_then(JsonValue::as_str)
                .is_some_and(|message| message.contains("SSC-A"))
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
    }

    #[test]
    fn population_comparison_reports_available_and_missing_samples() {
        let alpha_path = write_temp_test_fcs(
            "compare-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![10.0, 10.0, 1.0, 9.0], vec![25.0, 20.0, 5.0, 8.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "compare-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3", "CD4"],
                vec![vec![12.0, 11.0, 2.0, 8.5], vec![24.0, 19.0, 4.5, 7.5]],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("compare-alpha".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&gate);
        let _ = session.set_sample_group_label("compare-alpha", "Control");
        let _ = session.set_sample_group_label("compare-beta", "Treated");
        let comparison_metadata_payload = JsonValue::object([
            ("treatment", JsonValue::String("DMSO".to_string())),
            ("timepoint", JsonValue::String("Day 2".to_string())),
            ("donor", JsonValue::String("Donor 1".to_string())),
            ("replicate", JsonValue::String("A".to_string())),
            ("plate", JsonValue::String("Plate 7".to_string())),
            ("well", JsonValue::String("A01".to_string())),
            ("control_role", JsonValue::String("vehicle".to_string())),
            ("operator", JsonValue::String("Tech A".to_string())),
            ("cytometer", JsonValue::String("FACSymphony".to_string())),
            ("panel", JsonValue::String("CD3/CD4".to_string())),
        ])
        .stringify_canonical();
        let _ =
            session.set_sample_metadata_from_json("compare-alpha", &comparison_metadata_payload);
        let derived_metric_payload = JsonValue::object([
            ("kind", JsonValue::String("positive_fraction".to_string())),
            ("channel", JsonValue::String("CD3".to_string())),
            ("threshold", JsonValue::Number(1.5)),
        ])
        .stringify_canonical();
        let _ = session.set_derived_metric_from_json(&derived_metric_payload);

        let comparison = session.population_comparison("lymphocytes");
        assert_eq!(
            comparison.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(
            comparison
                .get("population_comparison")
                .and_then(|value| value.get("available_sample_count"))
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            comparison
                .get("population_comparison")
                .and_then(|value| value.get("missing_sample_count"))
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        let rows = comparison
            .get("population_comparison")
            .and_then(|value| value.get("samples"))
            .and_then(JsonValue::as_array)
            .expect("comparison rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].get("status").and_then(JsonValue::as_str),
            Some("available")
        );
        assert_eq!(
            rows[0]
                .get("metadata")
                .and_then(|metadata| metadata.get("treatment"))
                .and_then(JsonValue::as_str),
            Some("DMSO")
        );
        assert_eq!(
            rows[0]
                .get("derived_metric_status")
                .and_then(JsonValue::as_str),
            Some("available")
        );
        assert_eq!(
            rows[0]
                .get("derived_metric_value")
                .and_then(JsonValue::as_f64),
            Some(0.5)
        );
        assert_eq!(
            rows[1].get("status").and_then(JsonValue::as_str),
            Some("missing")
        );
        assert_eq!(
            rows[1]
                .get("derived_metric_status")
                .and_then(JsonValue::as_str),
            Some("missing_population")
        );
        let group_summaries = comparison
            .get("population_comparison")
            .and_then(|value| value.get("group_summaries"))
            .and_then(JsonValue::as_array)
            .expect("group summaries");
        assert_eq!(group_summaries.len(), 2);
        assert_eq!(
            group_summaries[0]
                .get("group_label")
                .and_then(JsonValue::as_str),
            Some("Control")
        );
        assert_eq!(
            group_summaries[0]
                .get("is_active_group")
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            group_summaries[0]
                .get("derived_metric_available_sample_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            group_summaries[0]
                .get("derived_metric_unavailable_sample_count")
                .and_then(JsonValue::as_u64),
            Some(0)
        );

        let _ = session.apply_active_template_to_other_samples();
        let applied_comparison = session.population_comparison("lymphocytes");
        assert_eq!(
            applied_comparison
                .get("population_comparison")
                .and_then(|value| value.get("available_sample_count"))
                .and_then(JsonValue::as_u64),
            Some(2)
        );
        assert_eq!(
            applied_comparison
                .get("population_comparison")
                .and_then(|value| value.get("group_summaries"))
                .and_then(JsonValue::as_array)
                .and_then(|rows| rows.get(1))
                .and_then(|row| row.get("mean_frequency_of_all"))
                .and_then(JsonValue::as_f64),
            Some(1.0)
        );
        assert_eq!(
            applied_comparison
                .get("population_comparison")
                .and_then(|value| value.get("group_summaries"))
                .and_then(JsonValue::as_array)
                .and_then(|rows| rows.get(1))
                .and_then(|row| row.get("mean_derived_metric_value"))
                .and_then(JsonValue::as_f64),
            Some(1.0)
        );
        assert_eq!(
            applied_comparison
                .get("population_comparison")
                .and_then(|value| value.get("group_summaries"))
                .and_then(JsonValue::as_array)
                .and_then(|rows| rows.get(1))
                .and_then(|row| row.get("delta_mean_derived_metric_value"))
                .and_then(JsonValue::as_f64),
            Some(0.5)
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
    }

    #[test]
    fn median_signal_derived_metric_round_trips_and_exports() {
        let alpha_path = write_temp_test_fcs(
            "median-metric-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![10.0, 10.0, 1.0], vec![20.0, 20.0, 5.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "median-metric-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![11.0, 11.0, 2.0], vec![21.0, 21.0, 8.0]],
                None,
            ),
        );
        let workspace_path = temp_workspace_path("median-metric");
        let export_path = temp_stats_export_path("median-metric");

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("median-metric-alpha".to_string()),
            ),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&gate);
        let _ = session.apply_active_template_to_other_samples();

        let derived_metric_payload = JsonValue::object([
            ("kind", JsonValue::String("median_signal".to_string())),
            ("channel", JsonValue::String("CD3".to_string())),
        ])
        .stringify_canonical();
        let metric = session.set_derived_metric_from_json(&derived_metric_payload);
        assert_eq!(
            metric
                .get("derived_metric")
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str),
            Some("median_signal")
        );

        let comparison = session.population_comparison("lymphocytes");
        let rows = comparison
            .get("population_comparison")
            .and_then(|value| value.get("samples"))
            .and_then(JsonValue::as_array)
            .expect("comparison rows");
        assert_eq!(
            rows.first()
                .and_then(|row| row.get("derived_metric_value"))
                .and_then(JsonValue::as_f64),
            Some(3.0)
        );
        assert_eq!(
            rows.get(1)
                .and_then(|row| row.get("derived_metric_value"))
                .and_then(JsonValue::as_f64),
            Some(5.0)
        );
        assert_eq!(
            rows.get(1)
                .and_then(|row| row.get("derived_metric_delta_value"))
                .and_then(JsonValue::as_f64),
            Some(2.0)
        );

        let saved = session.save_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            saved.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let mut reopened = DesktopSession::new().expect("session");
        let loaded = reopened.load_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str),
            Some("median_signal")
        );
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|value| value.get("channel"))
                .and_then(JsonValue::as_str),
            Some("CD3")
        );

        let exported = reopened.export_population_derived_metric_csv(
            "lymphocytes",
            export_path.to_string_lossy().as_ref(),
        );
        assert_eq!(
            exported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let csv = fs::read_to_string(&export_path).expect("derived metric csv");
        assert!(csv.contains("median_signal"));
        assert!(csv.contains("Median signal: CD3"));
        assert!(csv.contains(",3.000000,"));
        assert!(csv.contains(",5.000000,2.000000,"));

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(workspace_path);
        let _ = fs::remove_file(export_path);
    }

    #[test]
    fn geometric_mean_signal_reports_values_and_non_positive_inputs() {
        let alpha_path = write_temp_test_fcs(
            "gmfi-metric-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![10.0, 10.0, 1.0], vec![20.0, 20.0, 9.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "gmfi-metric-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![11.0, 11.0, 4.0], vec![21.0, 21.0, 16.0]],
                None,
            ),
        );
        let gamma_path = write_temp_test_fcs(
            "gmfi-metric-gamma",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![12.0, 12.0, 0.0], vec![22.0, 22.0, 16.0]],
                None,
            ),
        );
        let workspace_path = temp_workspace_path("gmfi-metric");

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
            JsonValue::String(gamma_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("gmfi-metric-alpha".to_string()),
            ),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&gate);
        let _ = session.apply_active_template_to_other_samples();

        let derived_metric_payload = JsonValue::object([
            (
                "kind",
                JsonValue::String("geometric_mean_signal".to_string()),
            ),
            ("channel", JsonValue::String("CD3".to_string())),
        ])
        .stringify_canonical();
        let metric = session.set_derived_metric_from_json(&derived_metric_payload);
        assert_eq!(
            metric
                .get("derived_metric")
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str),
            Some("geometric_mean_signal")
        );

        let comparison = session.population_comparison("lymphocytes");
        let rows = comparison
            .get("population_comparison")
            .and_then(|value| value.get("samples"))
            .and_then(JsonValue::as_array)
            .expect("comparison rows");
        assert_close(
            rows.first()
                .and_then(|row| row.get("derived_metric_value"))
                .and_then(JsonValue::as_f64)
                .expect("alpha gMFI"),
            3.0,
        );
        assert_close(
            rows.get(1)
                .and_then(|row| row.get("derived_metric_value"))
                .and_then(JsonValue::as_f64)
                .expect("beta gMFI"),
            8.0,
        );
        assert_close(
            rows.get(1)
                .and_then(|row| row.get("derived_metric_delta_value"))
                .and_then(JsonValue::as_f64)
                .expect("beta gMFI delta"),
            5.0,
        );
        assert_eq!(
            rows.get(2)
                .and_then(|row| row.get("derived_metric_status"))
                .and_then(JsonValue::as_str),
            Some("undefined")
        );
        assert!(
            rows.get(2)
                .and_then(|row| row.get("derived_metric_message"))
                .and_then(JsonValue::as_str)
                .is_some_and(|message| message.contains("strictly positive"))
        );

        let saved = session.save_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            saved.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let mut reopened = DesktopSession::new().expect("session");
        let loaded = reopened.load_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str),
            Some("geometric_mean_signal")
        );
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|value| value.get("channel"))
                .and_then(JsonValue::as_str),
            Some("CD3")
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(gamma_path);
        let _ = fs::remove_file(workspace_path);
    }

    #[test]
    fn stain_index_derived_metric_round_trips_and_exports() {
        let sample_path = write_temp_test_fcs(
            "stain-index-metric",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![
                    vec![10.0, 10.0, 1.0],
                    vec![11.0, 11.0, 3.0],
                    vec![50.0, 50.0, 8.0],
                    vec![51.0, 51.0, 12.0],
                ],
                None,
            ),
        );
        let workspace_path = temp_workspace_path("stain-index-metric");
        let export_path = temp_stats_export_path("stain-index-metric");

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![JsonValue::String(
            sample_path.to_string_lossy().to_string(),
        )])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let negative_gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("stain-index-metric".to_string()),
            ),
            ("population_id", JsonValue::String("negative".to_string())),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(20.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(20.0)),
        ])
        .stringify_canonical();
        assert_eq!(
            session
                .dispatch_json(&negative_gate)
                .get("status")
                .and_then(JsonValue::as_str),
            Some("ready")
        );
        let positive_gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("stain-index-metric".to_string()),
            ),
            ("population_id", JsonValue::String("positive".to_string())),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(40.0)),
            ("x_max", JsonValue::Number(60.0)),
            ("y_min", JsonValue::Number(40.0)),
            ("y_max", JsonValue::Number(60.0)),
        ])
        .stringify_canonical();
        assert_eq!(
            session
                .dispatch_json(&positive_gate)
                .get("status")
                .and_then(JsonValue::as_str),
            Some("ready")
        );

        let derived_metric_payload = JsonValue::object([
            ("kind", JsonValue::String("stain_index".to_string())),
            ("channel", JsonValue::String("CD3".to_string())),
            (
                "negative_population",
                JsonValue::String("negative".to_string()),
            ),
        ])
        .stringify_canonical();
        let metric = session.set_derived_metric_from_json(&derived_metric_payload);
        assert_eq!(
            metric
                .get("derived_metric")
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str),
            Some("stain_index")
        );

        let comparison = session.population_comparison("positive");
        let rows = comparison
            .get("population_comparison")
            .and_then(|value| value.get("samples"))
            .and_then(JsonValue::as_array)
            .expect("comparison rows");
        assert_close(
            rows.first()
                .and_then(|row| row.get("derived_metric_value"))
                .and_then(JsonValue::as_f64)
                .expect("stain index"),
            4.0,
        );

        let saved = session.save_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            saved.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let mut reopened = DesktopSession::new().expect("session");
        let loaded = reopened.load_workspace(workspace_path.to_string_lossy().as_ref());
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|value| value.get("kind"))
                .and_then(JsonValue::as_str),
            Some("stain_index")
        );
        assert_eq!(
            loaded
                .get("derived_metric")
                .and_then(|value| value.get("negative_population"))
                .and_then(JsonValue::as_str),
            Some("negative")
        );

        let exported = reopened.export_population_derived_metric_csv(
            "positive",
            export_path.to_string_lossy().as_ref(),
        );
        assert_eq!(
            exported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let csv = fs::read_to_string(&export_path).expect("derived metric csv");
        assert!(csv.contains("stain_index"));
        assert!(csv.contains("Stain index: CD3 vs negative"));
        assert!(csv.contains(",4.000000,"));

        let _ = fs::remove_file(sample_path);
        let _ = fs::remove_file(workspace_path);
        let _ = fs::remove_file(export_path);
    }

    #[test]
    fn population_comparison_cache_survives_view_actions_and_invalidates_scientific_changes() {
        let mut session = DesktopSession::new().expect("session");
        assert_eq!(session.comparison_cache.len(), 0);

        let first = session.population_comparison("__all__");
        assert_eq!(
            first.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(session.comparison_cache.len(), 1);

        let second = session.population_comparison("__all__");
        assert_eq!(first, second);
        assert_eq!(session.comparison_cache.len(), 1);

        let plot_id = session
            .snapshot_value()
            .expect("snapshot")
            .get("plots")
            .and_then(JsonValue::as_array)
            .and_then(|plots| plots.first())
            .and_then(|plot| plot.get("id"))
            .and_then(JsonValue::as_str)
            .expect("plot id")
            .to_string();
        let view_payload = JsonValue::object([
            ("kind", JsonValue::String("scale_plot_view".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            ("plot_id", JsonValue::String(plot_id)),
            ("factor", JsonValue::Number(1.2)),
        ])
        .stringify_canonical();
        let zoomed = session.dispatch_json(&view_payload);
        assert_eq!(
            zoomed.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(session.comparison_cache.len(), 1);

        let after_view = session.population_comparison("__all__");
        assert_eq!(first, after_view);
        assert_eq!(session.comparison_cache.len(), 1);

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            ("sample_id", JsonValue::String("desktop-demo".to_string())),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(60.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(60.0)),
        ])
        .stringify_canonical();
        let gated = session.dispatch_json(&gate);
        assert_eq!(
            gated.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(session.comparison_cache.len(), 0);

        let after_gate = session.population_comparison("__all__");
        assert_eq!(
            after_gate.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        assert_eq!(session.comparison_cache.len(), 1);
    }

    #[test]
    fn cohort_summary_reports_derived_metric_coverage_separately() {
        let alpha_path = write_temp_test_fcs(
            "metric-coverage-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![10.0, 10.0, 1.0], vec![20.0, 20.0, 5.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "metric-coverage-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD4"],
                vec![vec![12.0, 11.0, 8.0], vec![24.0, 19.0, 7.5]],
                None,
            ),
        );

        let mut session = DesktopSession::new().expect("session");
        let import_payload = JsonValue::Array(vec![
            JsonValue::String(alpha_path.to_string_lossy().to_string()),
            JsonValue::String(beta_path.to_string_lossy().to_string()),
        ])
        .stringify_canonical();
        let imported = session.import_fcs_json(&import_payload);
        assert_eq!(
            imported.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );

        let gate = JsonValue::object([
            ("kind", JsonValue::String("rectangle_gate".to_string())),
            (
                "sample_id",
                JsonValue::String("metric-coverage-alpha".to_string()),
            ),
            (
                "population_id",
                JsonValue::String("lymphocytes".to_string()),
            ),
            ("parent_population", JsonValue::Null),
            ("x_channel", JsonValue::String("FSC-A".to_string())),
            ("y_channel", JsonValue::String("SSC-A".to_string())),
            ("x_min", JsonValue::Number(0.0)),
            ("x_max", JsonValue::Number(30.0)),
            ("y_min", JsonValue::Number(0.0)),
            ("y_max", JsonValue::Number(30.0)),
        ])
        .stringify_canonical();
        let _ = session.dispatch_json(&gate);
        let _ = session.apply_active_template_to_other_samples();
        let _ = session.set_sample_group_label("metric-coverage-alpha", "Control");
        let _ = session.set_sample_group_label("metric-coverage-beta", "Treated");

        let derived_metric_payload = JsonValue::object([
            ("kind", JsonValue::String("positive_fraction".to_string())),
            ("channel", JsonValue::String("CD3".to_string())),
            ("threshold", JsonValue::Number(1.5)),
        ])
        .stringify_canonical();
        let _ = session.set_derived_metric_from_json(&derived_metric_payload);

        let comparison = session.population_comparison("lymphocytes");
        assert_eq!(
            comparison.get("status").and_then(JsonValue::as_str),
            Some("ready")
        );
        let rows = comparison
            .get("population_comparison")
            .and_then(|value| value.get("samples"))
            .and_then(JsonValue::as_array)
            .expect("comparison rows");
        assert_eq!(
            rows[1].get("status").and_then(JsonValue::as_str),
            Some("available")
        );
        assert_eq!(
            rows[1]
                .get("derived_metric_status")
                .and_then(JsonValue::as_str),
            Some("missing_channel")
        );

        let group_summaries = comparison
            .get("population_comparison")
            .and_then(|value| value.get("group_summaries"))
            .and_then(JsonValue::as_array)
            .expect("group summaries");
        assert_eq!(group_summaries.len(), 2);
        assert_eq!(
            group_summaries[1]
                .get("group_label")
                .and_then(JsonValue::as_str),
            Some("Treated")
        );
        assert_eq!(
            group_summaries[1]
                .get("available_sample_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            group_summaries[1]
                .get("derived_metric_available_sample_count")
                .and_then(JsonValue::as_u64),
            Some(0)
        );
        assert_eq!(
            group_summaries[1]
                .get("derived_metric_unavailable_sample_count")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            group_summaries[1]
                .get("mean_derived_metric_value")
                .map(|value| matches!(value, JsonValue::Null)),
            Some(true)
        );

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
    }

    #[test]
    fn ffi_can_export_batch_population_stats_csv() {
        let alpha_path = write_temp_test_fcs(
            "batch-export-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![10.0, 10.0], vec![20.0, 20.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "batch-export-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![11.0, 11.0], vec![21.0, 21.0]],
                None,
            ),
        );
        let export_path = temp_stats_export_path("ffi-batch-stats");

        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let import_payload = CString::new(
            JsonValue::Array(vec![
                JsonValue::String(alpha_path.to_string_lossy().to_string()),
                JsonValue::String(beta_path.to_string_lossy().to_string()),
            ])
            .stringify_canonical(),
        )
        .expect("import payload");
        let import_result =
            super::flowjoish_desktop_session_import_fcs_json(session, import_payload.as_ptr());
        unsafe { flowjoish_string_free(import_result) };

        let export_path_c =
            CString::new(export_path.to_string_lossy().to_string()).expect("export path");
        let export_payload =
            flowjoish_desktop_session_export_batch_stats_csv(session, export_path_c.as_ptr());
        assert!(!export_payload.is_null());
        unsafe { flowjoish_string_free(export_payload) };

        let gate_command = CString::new(
            JsonValue::object([
                ("kind", JsonValue::String("rectangle_gate".to_string())),
                (
                    "sample_id",
                    JsonValue::String("batch-export-alpha".to_string()),
                ),
                (
                    "population_id",
                    JsonValue::String("lymphocytes".to_string()),
                ),
                ("parent_population", JsonValue::Null),
                ("x_channel", JsonValue::String("FSC-A".to_string())),
                ("y_channel", JsonValue::String("SSC-A".to_string())),
                ("x_min", JsonValue::Number(0.0)),
                ("x_max", JsonValue::Number(30.0)),
                ("y_min", JsonValue::Number(0.0)),
                ("y_max", JsonValue::Number(30.0)),
            ])
            .stringify_canonical(),
        )
        .expect("gate command");
        let gate_payload = flowjoish_desktop_session_dispatch_json(session, gate_command.as_ptr());
        unsafe { flowjoish_string_free(gate_payload) };

        let apply_payload =
            flowjoish_desktop_session_apply_active_template_to_other_samples(session);
        assert!(!apply_payload.is_null());
        unsafe { flowjoish_string_free(apply_payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let exported = fs::read_to_string(&export_path).expect("read batch stats export");
        assert!(exported.contains("batch-export-alpha"));
        assert!(exported.contains("batch-export-beta"));

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(export_path);
    }

    #[test]
    fn ffi_can_export_population_comparison_csv() {
        let alpha_path = write_temp_test_fcs(
            "comparison-export-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![10.0, 10.0], vec![20.0, 20.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "comparison-export-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![11.0, 11.0], vec![21.0, 21.0]],
                None,
            ),
        );
        let export_path = temp_stats_export_path("ffi-population-comparison");

        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let import_payload = CString::new(
            JsonValue::Array(vec![
                JsonValue::String(alpha_path.to_string_lossy().to_string()),
                JsonValue::String(beta_path.to_string_lossy().to_string()),
            ])
            .stringify_canonical(),
        )
        .expect("import payload");
        let import_result =
            super::flowjoish_desktop_session_import_fcs_json(session, import_payload.as_ptr());
        unsafe { flowjoish_string_free(import_result) };

        let gate_command = CString::new(
            JsonValue::object([
                ("kind", JsonValue::String("rectangle_gate".to_string())),
                (
                    "sample_id",
                    JsonValue::String("comparison-export-alpha".to_string()),
                ),
                (
                    "population_id",
                    JsonValue::String("lymphocytes".to_string()),
                ),
                ("parent_population", JsonValue::Null),
                ("x_channel", JsonValue::String("FSC-A".to_string())),
                ("y_channel", JsonValue::String("SSC-A".to_string())),
                ("x_min", JsonValue::Number(0.0)),
                ("x_max", JsonValue::Number(30.0)),
                ("y_min", JsonValue::Number(0.0)),
                ("y_max", JsonValue::Number(30.0)),
            ])
            .stringify_canonical(),
        )
        .expect("gate command");
        let gate_payload = flowjoish_desktop_session_dispatch_json(session, gate_command.as_ptr());
        unsafe { flowjoish_string_free(gate_payload) };
        let alpha_id = CString::new("comparison-export-alpha").expect("alpha sample id");
        let control_group = CString::new("Control").expect("control group");
        let alpha_group_payload = flowjoish_desktop_session_set_sample_group_label(
            session,
            alpha_id.as_ptr(),
            control_group.as_ptr(),
        );
        unsafe { flowjoish_string_free(alpha_group_payload) };
        let beta_id = CString::new("comparison-export-beta").expect("beta sample id");
        let treated_group = CString::new("Treated").expect("treated group");
        let beta_group_payload = flowjoish_desktop_session_set_sample_group_label(
            session,
            beta_id.as_ptr(),
            treated_group.as_ptr(),
        );
        unsafe { flowjoish_string_free(beta_group_payload) };

        let population_key = CString::new("lymphocytes").expect("population key");
        let export_path_c =
            CString::new(export_path.to_string_lossy().to_string()).expect("export path");
        let export_payload = flowjoish_desktop_session_export_population_comparison_csv(
            session,
            population_key.as_ptr(),
            export_path_c.as_ptr(),
        );
        assert!(!export_payload.is_null());
        unsafe { flowjoish_string_free(export_payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let exported = fs::read_to_string(&export_path).expect("read population comparison export");
        assert!(exported.starts_with(
            "population_key,population_id,active_sample_id,active_group_label,sample_id,display_name,group_label,treatment,timepoint,donor,replicate,plate,well,control_role,operator,cytometer,panel,source_path,status,is_active_sample,matched_events,parent_events,frequency_of_all,frequency_of_parent,delta_frequency_of_all,delta_frequency_of_parent\n"
        ));
        assert!(exported.contains("lymphocytes"));
        assert!(exported.contains("comparison-export-alpha"));
        assert!(exported.contains("comparison-export-beta"));

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(export_path);
    }

    #[test]
    fn ffi_can_export_population_group_summary_csv() {
        let alpha_path = write_temp_test_fcs(
            "group-summary-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![10.0, 10.0], vec![20.0, 20.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "group-summary-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A"],
                vec![vec![11.0, 11.0], vec![21.0, 21.0]],
                None,
            ),
        );
        let export_path = temp_stats_export_path("ffi-group-summary");

        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());
        let import_payload = CString::new(
            JsonValue::Array(vec![
                JsonValue::String(alpha_path.to_string_lossy().to_string()),
                JsonValue::String(beta_path.to_string_lossy().to_string()),
            ])
            .stringify_canonical(),
        )
        .expect("import payload");
        let import_result =
            super::flowjoish_desktop_session_import_fcs_json(session, import_payload.as_ptr());
        unsafe { flowjoish_string_free(import_result) };
        let alpha_id = CString::new("group-summary-alpha").expect("alpha sample id");
        let control_group = CString::new("Control").expect("control group");
        let alpha_group_payload = flowjoish_desktop_session_set_sample_group_label(
            session,
            alpha_id.as_ptr(),
            control_group.as_ptr(),
        );
        unsafe { flowjoish_string_free(alpha_group_payload) };
        let beta_id = CString::new("group-summary-beta").expect("beta sample id");
        let treated_group = CString::new("Treated").expect("treated group");
        let beta_group_payload = flowjoish_desktop_session_set_sample_group_label(
            session,
            beta_id.as_ptr(),
            treated_group.as_ptr(),
        );
        unsafe { flowjoish_string_free(beta_group_payload) };

        let gate_command = CString::new(
            JsonValue::object([
                ("kind", JsonValue::String("rectangle_gate".to_string())),
                (
                    "sample_id",
                    JsonValue::String("group-summary-alpha".to_string()),
                ),
                (
                    "population_id",
                    JsonValue::String("lymphocytes".to_string()),
                ),
                ("parent_population", JsonValue::Null),
                ("x_channel", JsonValue::String("FSC-A".to_string())),
                ("y_channel", JsonValue::String("SSC-A".to_string())),
                ("x_min", JsonValue::Number(0.0)),
                ("x_max", JsonValue::Number(30.0)),
                ("y_min", JsonValue::Number(0.0)),
                ("y_max", JsonValue::Number(30.0)),
            ])
            .stringify_canonical(),
        )
        .expect("gate command");
        let gate_payload = flowjoish_desktop_session_dispatch_json(session, gate_command.as_ptr());
        unsafe { flowjoish_string_free(gate_payload) };
        let apply_payload =
            flowjoish_desktop_session_apply_active_template_to_other_samples(session);
        unsafe { flowjoish_string_free(apply_payload) };

        let population_key = CString::new("lymphocytes").expect("population key");
        let export_path_c =
            CString::new(export_path.to_string_lossy().to_string()).expect("export path");
        let export_payload = flowjoish_desktop_session_export_population_group_summary_csv(
            session,
            population_key.as_ptr(),
            export_path_c.as_ptr(),
        );
        assert!(!export_payload.is_null());
        unsafe { flowjoish_string_free(export_payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let exported = fs::read_to_string(&export_path).expect("read cohort summary export");
        assert!(exported.starts_with(
            "population_key,population_id,active_sample_id,active_group_label,group_label,is_active_group,sample_count,available_sample_count,missing_sample_count,derived_metric_available_sample_count,derived_metric_unavailable_sample_count,total_matched_events,total_parent_events,mean_frequency_of_all,mean_frequency_of_parent,delta_mean_frequency_of_all,delta_mean_frequency_of_parent,mean_derived_metric_value,delta_mean_derived_metric_value\n"
        ));
        assert!(exported.contains("lymphocytes"));

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(export_path);
    }

    #[test]
    fn ffi_can_set_and_export_population_derived_metric_csv() {
        let alpha_path = write_temp_test_fcs(
            "derived-metric-alpha",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![10.0, 10.0, 1.0], vec![20.0, 20.0, 5.0]],
                None,
            ),
        );
        let beta_path = write_temp_test_fcs(
            "derived-metric-beta",
            build_test_fcs(
                vec!["FSC-A", "SSC-A", "CD3"],
                vec![vec![11.0, 11.0, 2.0], vec![21.0, 21.0, 4.0]],
                None,
            ),
        );
        let export_path = temp_stats_export_path("ffi-derived-metric");

        let session = flowjoish_desktop_session_new();
        assert!(!session.is_null());

        let import_payload = CString::new(
            JsonValue::Array(vec![
                JsonValue::String(alpha_path.to_string_lossy().to_string()),
                JsonValue::String(beta_path.to_string_lossy().to_string()),
            ])
            .stringify_canonical(),
        )
        .expect("import payload");
        let import_result =
            super::flowjoish_desktop_session_import_fcs_json(session, import_payload.as_ptr());
        unsafe { flowjoish_string_free(import_result) };

        let gate_command = CString::new(
            JsonValue::object([
                ("kind", JsonValue::String("rectangle_gate".to_string())),
                (
                    "sample_id",
                    JsonValue::String("derived-metric-alpha".to_string()),
                ),
                (
                    "population_id",
                    JsonValue::String("lymphocytes".to_string()),
                ),
                ("parent_population", JsonValue::Null),
                ("x_channel", JsonValue::String("FSC-A".to_string())),
                ("y_channel", JsonValue::String("SSC-A".to_string())),
                ("x_min", JsonValue::Number(0.0)),
                ("x_max", JsonValue::Number(30.0)),
                ("y_min", JsonValue::Number(0.0)),
                ("y_max", JsonValue::Number(30.0)),
            ])
            .stringify_canonical(),
        )
        .expect("gate command");
        let gate_payload = flowjoish_desktop_session_dispatch_json(session, gate_command.as_ptr());
        unsafe { flowjoish_string_free(gate_payload) };
        let apply_payload =
            flowjoish_desktop_session_apply_active_template_to_other_samples(session);
        unsafe { flowjoish_string_free(apply_payload) };

        let metric_payload = CString::new(
            JsonValue::object([
                ("kind", JsonValue::String("positive_fraction".to_string())),
                ("channel", JsonValue::String("CD3".to_string())),
                ("threshold", JsonValue::Number(1.5)),
            ])
            .stringify_canonical(),
        )
        .expect("metric payload");
        let metric_result =
            flowjoish_desktop_session_set_derived_metric_json(session, metric_payload.as_ptr());
        assert!(!metric_result.is_null());
        unsafe { flowjoish_string_free(metric_result) };

        let population_key = CString::new("lymphocytes").expect("population key");
        let export_path_c =
            CString::new(export_path.to_string_lossy().to_string()).expect("export path");
        let export_payload = flowjoish_desktop_session_export_population_derived_metric_csv(
            session,
            population_key.as_ptr(),
            export_path_c.as_ptr(),
        );
        assert!(!export_payload.is_null());
        unsafe { flowjoish_string_free(export_payload) };
        unsafe { flowjoish_desktop_session_free(session) };

        let exported = fs::read_to_string(&export_path).expect("read derived metric export");
        assert!(exported.starts_with(
            "population_key,population_id,active_sample_id,metric_kind,metric_label,sample_id,display_name,group_label,treatment,timepoint,donor,replicate,plate,well,control_role,operator,cytometer,panel,status,is_active_sample,value,delta_value,message\n"
        ));
        assert!(exported.contains("positive_fraction"));
        assert!(exported.contains("derived-metric-alpha"));
        assert!(exported.contains("derived-metric-beta"));
        assert!(exported.contains("0.500000"));

        let _ = fs::remove_file(alpha_path);
        let _ = fs::remove_file(beta_path);
        let _ = fs::remove_file(export_path);
    }

    fn write_temp_test_fcs(prefix: &str, bytes: Vec<u8>) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "flowjoish-desktop-bridge-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).expect("create temp directory");
        let path = directory.join(format!("{prefix}.fcs"));
        fs::write(&path, bytes).expect("write fcs file");
        path
    }

    fn temp_workspace_path(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "flowjoish-desktop-bridge-{prefix}-{}-{nanos}.parallax.json",
            std::process::id()
        ))
    }

    fn temp_stats_export_path(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "flowjoish-desktop-bridge-{prefix}-{}-{nanos}.csv",
            std::process::id()
        ))
    }

    fn temp_bundle_path(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "flowjoish-desktop-bridge-{prefix}-{}-{nanos}.parallax",
            std::process::id()
        ))
    }

    fn temp_gate_template_path(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "flowjoish-desktop-bridge-{prefix}-{}-{nanos}.parallax-template.json",
            std::process::id()
        ))
    }

    fn build_test_fcs(
        channels: Vec<&str>,
        rows: Vec<Vec<f64>>,
        extra_metadata: Option<(&str, &str)>,
    ) -> Vec<u8> {
        build_test_fcs_with_extra_metadata(
            channels,
            rows,
            extra_metadata.into_iter().collect::<Vec<_>>(),
        )
    }

    fn build_test_fcs_with_extra_metadata(
        channels: Vec<&str>,
        rows: Vec<Vec<f64>>,
        extra_metadata: Vec<(&str, &str)>,
    ) -> Vec<u8> {
        let delimiter = '/';
        let event_count = rows.len();
        let parameter_count = channels.len();
        let mut metadata = vec![
            ("$TOT".to_string(), event_count.to_string()),
            ("$PAR".to_string(), parameter_count.to_string()),
            ("$DATATYPE".to_string(), "F".to_string()),
            ("$BYTEORD".to_string(), "1,2,3,4".to_string()),
            ("$MODE".to_string(), "L".to_string()),
            ("$NEXTDATA".to_string(), "0".to_string()),
        ];

        for (index, name) in channels.iter().enumerate() {
            let channel_index = index + 1;
            metadata.push((format!("$P{channel_index}N"), (*name).to_string()));
            metadata.push((format!("$P{channel_index}B"), "32".to_string()));
            metadata.push((format!("$P{channel_index}R"), "262144".to_string()));
        }

        for (key, value) in extra_metadata {
            metadata.push((key.to_string(), value.to_string()));
        }

        let data_bytes = rows
            .iter()
            .flat_map(|row| {
                row.iter()
                    .flat_map(|value| (*value as f32).to_le_bytes())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();

        let text_start = 58usize;
        let mut text = build_text_segment(delimiter, &metadata);
        let mut data_start = text_start + text.len();
        let mut data_end = data_start + data_bytes.len().saturating_sub(1);

        metadata.push(("$BEGINDATA".to_string(), data_start.to_string()));
        metadata.push(("$ENDDATA".to_string(), data_end.to_string()));
        text = build_text_segment(delimiter, &metadata);
        data_start = text_start + text.len();
        data_end = data_start + data_bytes.len().saturating_sub(1);

        let mut header = vec![b' '; 58];
        header[0..6].copy_from_slice(b"FCS3.1");
        write_field(&mut header, 10, 18, text_start);
        write_field(&mut header, 18, 26, text_start + text.len() - 1);
        write_field(&mut header, 26, 34, data_start);
        write_field(&mut header, 34, 42, data_end);
        write_field(&mut header, 42, 50, 0);
        write_field(&mut header, 50, 58, 0);

        let mut bytes = header;
        bytes.extend_from_slice(&text);
        bytes.extend_from_slice(&data_bytes);
        bytes
    }

    fn build_chained_test_fcs() -> Vec<u8> {
        let mut second_offset = 0usize;
        loop {
            let first_next = second_offset.to_string();
            let first = build_test_fcs_with_extra_metadata(
                vec!["FSC-A"],
                vec![vec![1.0]],
                vec![("$FIL", "first.fcs"), ("$NEXTDATA", first_next.as_str())],
            );
            let second = build_test_fcs_with_extra_metadata(
                vec!["FSC-A"],
                vec![vec![2.0]],
                vec![("$FIL", "second.fcs")],
            );
            let actual_second_offset = first.len();
            if actual_second_offset == second_offset {
                let mut bytes = first;
                bytes.extend_from_slice(&second);
                return bytes;
            }
            second_offset = actual_second_offset;
        }
    }

    fn build_text_segment(delimiter: char, metadata: &[(String, String)]) -> Vec<u8> {
        let delimiter = delimiter as u8;
        let mut bytes = vec![delimiter];
        for (key, value) in metadata {
            bytes.extend_from_slice(&escape_value(key, delimiter));
            bytes.push(delimiter);
            bytes.extend_from_slice(&escape_value(value, delimiter));
            bytes.push(delimiter);
        }
        bytes
    }

    fn escape_value(value: &str, delimiter: u8) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(value.len());
        for byte in value.as_bytes() {
            if *byte == delimiter {
                bytes.push(delimiter);
            }
            bytes.push(*byte);
        }
        bytes
    }

    fn write_field(header: &mut [u8], start: usize, end: usize, value: usize) {
        let width = end - start;
        let text = format!("{value:>width$}");
        header[start..end].copy_from_slice(text.as_bytes());
    }
}
