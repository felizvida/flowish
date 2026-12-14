use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};

use crate::gating::{SampleError, SampleFrame};
use crate::json::JsonValue;

#[derive(Clone, Debug, PartialEq)]
pub struct CompensationMatrix {
    pub source_key: String,
    pub dimension: usize,
    pub parameter_names: Vec<String>,
    pub values: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChannelTransform {
    Linear,
    SignedLog10,
    Asinh {
        cofactor: f64,
    },
    Biexponential {
        width_basis: f64,
        positive_decades: f64,
        negative_decades: f64,
    },
    Logicle {
        decades: f64,
        linear_width: f64,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SampleAnalysisProfile {
    pub compensation_enabled: bool,
    pub transforms: BTreeMap<String, ChannelTransform>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnalysisError {
    MissingCompensation,
    InvalidCompensation(String),
    MissingCompensationChannel(String),
    UnknownTransformChannel(String),
    InvalidTransform(String),
    Sample(SampleError),
}

impl Display for AnalysisError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCompensation => write!(f, "sample does not provide a compensation matrix"),
            Self::InvalidCompensation(message) => f.write_str(message),
            Self::MissingCompensationChannel(channel) => {
                write!(
                    f,
                    "compensation matrix references unknown channel '{channel}'"
                )
            }
            Self::UnknownTransformChannel(channel) => {
                write!(f, "transform references unknown channel '{channel}'")
            }
            Self::InvalidTransform(message) => f.write_str(message),
            Self::Sample(error) => Display::fmt(error, f),
        }
    }
}

impl Error for AnalysisError {}

impl From<SampleError> for AnalysisError {
    fn from(value: SampleError) -> Self {
        Self::Sample(value)
    }
}

impl ChannelTransform {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::SignedLog10 => "signed_log10",
            Self::Asinh { .. } => "asinh",
            Self::Biexponential { .. } => "biexponential",
            Self::Logicle { .. } => "logicle",
        }
    }

    pub fn apply(&self, value: f64) -> Result<f64, AnalysisError> {
        if !value.is_finite() {
            return Err(AnalysisError::InvalidTransform(
                "transform input must be finite".to_string(),
            ));
        }

        let transformed = match self {
            Self::Linear => value,
            Self::SignedLog10 => value.signum() * (1.0 + value.abs()).log10(),
            Self::Asinh { cofactor } => {
                require_positive_finite(*cofactor, "asinh cofactor")?;
                (value / cofactor).asinh()
            }
            Self::Biexponential {
                width_basis,
                positive_decades,
                negative_decades,
            } => {
                require_positive_finite(*width_basis, "biexponential width basis")?;
                require_positive_finite(*positive_decades, "biexponential positive decades")?;
                require_positive_finite(*negative_decades, "biexponential negative decades")?;

                let decades = if value >= 0.0 {
                    *positive_decades
                } else {
                    *negative_decades
                };
                let normalized = value.abs() / width_basis;
                let linear_component = normalized / (1.0 + normalized);
                let log_component = normalized.ln_1p() / std::f64::consts::LN_10;
                value.signum() * ((linear_component + log_component) / decades)
            }
            Self::Logicle {
                decades,
                linear_width,
            } => {
                require_positive_finite(*decades, "logicle decades")?;
                require_positive_finite(*linear_width, "logicle linear width")?;

                let normalized = value.abs() / linear_width;
                let linear_component = (normalized / (1.0 + normalized)) * linear_width;
                let log_component = normalized.ln_1p() / std::f64::consts::LN_10;
                value.signum() * ((linear_component + log_component) / decades)
            }
        };

        if transformed.is_finite() {
            Ok(transformed)
        } else {
            Err(AnalysisError::InvalidTransform(
                "transform produced a non-finite result".to_string(),
            ))
        }
    }
}

fn require_positive_finite(value: f64, label: &str) -> Result<(), AnalysisError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(AnalysisError::InvalidTransform(format!(
            "{label} must be a positive finite number"
        )));
    }
    Ok(())
}

impl ChannelTransform {
    /// Map a transformed (display/gate-space) value back to the linear scale.
    ///
    /// Every supported transform is strictly increasing, so the inverse is
    /// unique. Linear, signed-log10 and asinh have closed forms; the
    /// biexponential and logicle presets are inverted by bisection.
    pub fn inverse(&self, transformed: f64) -> Result<f64, AnalysisError> {
        if !transformed.is_finite() {
            return Err(AnalysisError::InvalidTransform(
                "inverse transform input must be finite".to_string(),
            ));
        }

        let value = match self {
            Self::Linear => transformed,
            Self::SignedLog10 => transformed.signum() * (10f64.powf(transformed.abs()) - 1.0),
            Self::Asinh { cofactor } => {
                require_positive_finite(*cofactor, "asinh cofactor")?;
                cofactor * transformed.sinh()
            }
            Self::Biexponential { .. } | Self::Logicle { .. } => {
                self.inverse_by_bisection(transformed)?
            }
        };

        if value.is_finite() {
            Ok(value)
        } else {
            Err(AnalysisError::InvalidTransform(
                "inverse transform produced a non-finite result".to_string(),
            ))
        }
    }

    fn inverse_by_bisection(&self, target: f64) -> Result<f64, AnalysisError> {
        if target == 0.0 {
            return Ok(0.0);
        }
        let direction = target.signum();
        let mut low = 0.0f64;
        let mut high = direction;
        // Expand until the bracket contains the target.
        loop {
            let reached = self.apply(high)?;
            if (direction > 0.0 && reached >= target) || (direction < 0.0 && reached <= target) {
                break;
            }
            low = high;
            high *= 2.0;
            if !high.is_finite() || high.abs() > 1e300 {
                return Err(AnalysisError::InvalidTransform(
                    "inverse transform target is out of range".to_string(),
                ));
            }
        }
        for _ in 0..200 {
            let middle = 0.5 * (low + high);
            if middle == low || middle == high {
                break;
            }
            let reached = self.apply(middle)?;
            if (direction > 0.0 && reached < target) || (direction < 0.0 && reached > target) {
                low = middle;
            } else {
                high = middle;
            }
        }
        Ok(0.5 * (low + high))
    }

    /// Re-express a value from one transformed space in another.
    pub fn map_between(
        from: &ChannelTransform,
        to: &ChannelTransform,
        value: f64,
    ) -> Result<f64, AnalysisError> {
        if from == to {
            return Ok(value);
        }
        to.apply(from.inverse(value)?)
    }

    pub fn to_json_value(&self) -> JsonValue {
        match self {
            Self::Linear => JsonValue::object([("kind", JsonValue::String("linear".to_string()))]),
            Self::SignedLog10 => {
                JsonValue::object([("kind", JsonValue::String("signed_log10".to_string()))])
            }
            Self::Asinh { cofactor } => JsonValue::object([
                ("kind", JsonValue::String("asinh".to_string())),
                ("cofactor", JsonValue::Number(*cofactor)),
            ]),
            Self::Biexponential {
                width_basis,
                positive_decades,
                negative_decades,
            } => JsonValue::object([
                ("kind", JsonValue::String("biexponential".to_string())),
                ("width_basis", JsonValue::Number(*width_basis)),
                ("positive_decades", JsonValue::Number(*positive_decades)),
                ("negative_decades", JsonValue::Number(*negative_decades)),
            ]),
            Self::Logicle {
                decades,
                linear_width,
            } => JsonValue::object([
                ("kind", JsonValue::String("logicle".to_string())),
                ("decades", JsonValue::Number(*decades)),
                ("linear_width", JsonValue::Number(*linear_width)),
            ]),
        }
    }

    /// Parse the JSON form produced by [`ChannelTransform::to_json_value`].
    /// Missing preset parameters fall back to the desktop defaults.
    pub fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let kind = value
            .get("kind")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "missing field 'kind'".to_string())?;
        let number = |field: &str, default: f64| {
            value
                .get(field)
                .and_then(JsonValue::as_f64)
                .unwrap_or(default)
        };
        match kind {
            "linear" => Ok(Self::Linear),
            "signed_log10" => Ok(Self::SignedLog10),
            "asinh" => Ok(Self::Asinh {
                cofactor: number("cofactor", 150.0),
            }),
            "biexponential" => Ok(Self::Biexponential {
                width_basis: number("width_basis", 120.0),
                positive_decades: number("positive_decades", 4.5),
                negative_decades: number("negative_decades", 1.0),
            }),
            "logicle" => Ok(Self::Logicle {
                decades: number("decades", 4.5),
                linear_width: number("linear_width", 12.0),
            }),
            other => Err(format!("unknown transform kind '{other}'")),
        }
    }
}

impl SampleAnalysisProfile {
    pub fn transform_for(&self, channel: &str) -> ChannelTransform {
        self.transforms
            .get(channel)
            .cloned()
            .unwrap_or(ChannelTransform::Linear)
    }
}

pub fn apply_sample_analysis(
    raw_sample: &SampleFrame,
    compensation: Option<&CompensationMatrix>,
    profile: &SampleAnalysisProfile,
) -> Result<SampleFrame, AnalysisError> {
    let mut events = raw_sample.events().to_vec();

    if profile.compensation_enabled {
        let matrix = compensation.ok_or(AnalysisError::MissingCompensation)?;
        apply_compensation_in_place(&mut events, raw_sample, matrix)?;
    }

    for (channel, transform) in &profile.transforms {
        let channel_index = raw_sample
            .channel_index(channel)
            .ok_or_else(|| AnalysisError::UnknownTransformChannel(channel.clone()))?;
        for row in &mut events {
            row[channel_index] = transform.apply(row[channel_index])?;
        }
    }

    SampleFrame::new(
        raw_sample.sample_id().to_string(),
        raw_sample.channels().to_vec(),
        events,
    )
    .map_err(AnalysisError::from)
}

fn apply_compensation_in_place(
    events: &mut [Vec<f64>],
    sample: &SampleFrame,
    matrix: &CompensationMatrix,
) -> Result<(), AnalysisError> {
    if matrix.dimension == 0 {
        return Err(AnalysisError::InvalidCompensation(
            "compensation matrix dimension must be positive".to_string(),
        ));
    }
    if matrix.parameter_names.len() != matrix.dimension {
        return Err(AnalysisError::InvalidCompensation(format!(
            "compensation matrix expected {} parameter names but found {}",
            matrix.dimension,
            matrix.parameter_names.len()
        )));
    }
    if matrix.values.len() != matrix.dimension * matrix.dimension {
        return Err(AnalysisError::InvalidCompensation(format!(
            "compensation matrix expected {} values but found {}",
            matrix.dimension * matrix.dimension,
            matrix.values.len()
        )));
    }
    if matrix.values.iter().any(|value| !value.is_finite()) {
        return Err(AnalysisError::InvalidCompensation(
            "compensation matrix values must be finite".to_string(),
        ));
    }
    let mut seen_parameters = BTreeSet::new();
    for channel in &matrix.parameter_names {
        if !seen_parameters.insert(channel) {
            return Err(AnalysisError::InvalidCompensation(format!(
                "compensation matrix includes duplicate channel '{channel}'"
            )));
        }
    }

    let channel_indices = matrix
        .parameter_names
        .iter()
        .map(|channel| {
            sample
                .channel_index(channel)
                .ok_or_else(|| AnalysisError::MissingCompensationChannel(channel.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let inverse = invert_matrix(matrix.dimension, &matrix.values)?;

    // FCS $SPILLOVER / $SPILL matrices are row-major with row i describing how
    // much of detector i's signal appears in each other detector. Observed
    // events are therefore `observed = true · S` (row vector times matrix), and
    // compensation is `true = observed · S⁻¹`, matching flowCore
    // (`exprs %*% solve(spill)`) and FlowKit.
    for row in events {
        let observed = channel_indices
            .iter()
            .map(|index| row[*index])
            .collect::<Vec<_>>();
        let corrected = multiply_row_vector_matrix(&observed, &inverse, matrix.dimension);
        for (position, channel_index) in channel_indices.iter().enumerate() {
            row[*channel_index] = corrected[position];
        }
    }

    Ok(())
}

fn invert_matrix(dimension: usize, values: &[f64]) -> Result<Vec<f64>, AnalysisError> {
    const EPSILON: f64 = 1e-12;

    let width = dimension * 2;
    let mut augmented = vec![0.0; dimension * width];
    for row in 0..dimension {
        for column in 0..dimension {
            augmented[row * width + column] = values[row * dimension + column];
        }
        augmented[row * width + dimension + row] = 1.0;
    }

    for pivot in 0..dimension {
        let mut best_row = pivot;
        let mut best_value = augmented[pivot * width + pivot].abs();
        for row in (pivot + 1)..dimension {
            let candidate = augmented[row * width + pivot].abs();
            if candidate > best_value {
                best_row = row;
                best_value = candidate;
            }
        }

        if best_value <= EPSILON {
            return Err(AnalysisError::InvalidCompensation(
                "compensation matrix is not invertible".to_string(),
            ));
        }

        if best_row != pivot {
            for column in 0..width {
                augmented.swap(pivot * width + column, best_row * width + column);
            }
        }

        let pivot_value = augmented[pivot * width + pivot];
        for column in 0..width {
            augmented[pivot * width + column] /= pivot_value;
        }

        for row in 0..dimension {
            if row == pivot {
                continue;
            }
            let factor = augmented[row * width + pivot];
            if factor.abs() <= EPSILON {
                continue;
            }
            for column in 0..width {
                augmented[row * width + column] -= factor * augmented[pivot * width + column];
            }
        }
    }

    let mut inverse = vec![0.0; dimension * dimension];
    for row in 0..dimension {
        for column in 0..dimension {
            inverse[row * dimension + column] = augmented[row * width + dimension + column];
        }
    }
    Ok(inverse)
}

fn multiply_row_vector_matrix(vector: &[f64], matrix: &[f64], dimension: usize) -> Vec<f64> {
    (0..dimension)
        .map(|column| {
            (0..dimension)
                .map(|row| vector[row] * matrix[row * dimension + column])
                .sum()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        AnalysisError, ChannelTransform, CompensationMatrix, SampleAnalysisProfile,
        apply_sample_analysis,
    };
    use crate::gating::SampleFrame;

    fn sample() -> SampleFrame {
        SampleFrame::new(
            "sample-a",
            vec!["FL1".to_string(), "FL2".to_string(), "SSC-A".to_string()],
            vec![vec![110.0, 70.0, 10.0], vec![220.0, 140.0, 20.0]],
        )
        .expect("valid sample")
    }

    #[test]
    fn compensation_is_applied_by_inverting_spillover_matrix() {
        let matrix = CompensationMatrix {
            source_key: "$SPILLOVER".to_string(),
            dimension: 2,
            parameter_names: vec!["FL1".to_string(), "FL2".to_string()],
            values: vec![1.0, 0.2, 0.0, 1.0],
        };
        let profile = SampleAnalysisProfile {
            compensation_enabled: true,
            transforms: BTreeMap::new(),
        };

        let processed = apply_sample_analysis(&sample(), Some(&matrix), &profile)
            .expect("compensation succeeds");

        // FL1 spills 20% into FL2: FL1 is untouched and FL2 loses 0.2 × FL1.
        assert!((processed.events()[0][0] - 110.0).abs() < 1e-9);
        assert!((processed.events()[0][1] - 48.0).abs() < 1e-9);
        assert!((processed.events()[1][0] - 220.0).abs() < 1e-9);
        assert!((processed.events()[1][1] - 96.0).abs() < 1e-9);
        assert_eq!(processed.events()[0][2], 10.0);
    }

    #[test]
    fn compensation_recovers_true_signal_from_asymmetric_spillover() {
        // observed = true · S for true = [1000, 200, 50] and [10, 800, 400];
        // compensating must recover the true values (flowCore convention).
        let raw = SampleFrame::new(
            "sample-b",
            vec!["A".to_string(), "B".to_string(), "C".to_string()],
            vec![vec![1004.0, 354.0, 160.0], vec![26.0, 833.5, 640.5]],
        )
        .expect("valid sample");
        let matrix = CompensationMatrix {
            source_key: "$SPILLOVER".to_string(),
            dimension: 3,
            parameter_names: vec!["A".to_string(), "B".to_string(), "C".to_string()],
            values: vec![1.0, 0.15, 0.05, 0.02, 1.0, 0.30, 0.0, 0.08, 1.0],
        };
        let profile = SampleAnalysisProfile {
            compensation_enabled: true,
            transforms: BTreeMap::new(),
        };

        let processed =
            apply_sample_analysis(&raw, Some(&matrix), &profile).expect("compensation succeeds");

        let expected = [[1000.0, 200.0, 50.0], [10.0, 800.0, 400.0]];
        for (row, expected_row) in processed.events().iter().zip(expected.iter()) {
            for (actual, expected) in row.iter().zip(expected_row.iter()) {
                assert!(
                    (actual - expected).abs() < 1e-9,
                    "expected {expected}, got {actual}"
                );
            }
        }
    }

    #[test]
    fn transforms_are_applied_per_channel_after_compensation() {
        let mut transforms = BTreeMap::new();
        transforms.insert("FL1".to_string(), ChannelTransform::SignedLog10);
        transforms.insert("FL2".to_string(), ChannelTransform::Asinh { cofactor: 5.0 });
        let profile = SampleAnalysisProfile {
            compensation_enabled: false,
            transforms,
        };

        let processed =
            apply_sample_analysis(&sample(), None, &profile).expect("transforms succeed");

        assert!((processed.events()[0][0] - (111.0f64).log10()).abs() < 1e-9);
        assert!((processed.events()[0][1] - (14.0f64).asinh()).abs() < 1e-9);
        assert_eq!(processed.events()[0][2], 10.0);
    }

    #[test]
    fn inverse_transforms_round_trip_for_every_preset() {
        let transforms = [
            ChannelTransform::Linear,
            ChannelTransform::SignedLog10,
            ChannelTransform::Asinh { cofactor: 150.0 },
            ChannelTransform::Biexponential {
                width_basis: 120.0,
                positive_decades: 4.5,
                negative_decades: 1.0,
            },
            ChannelTransform::Logicle {
                decades: 4.5,
                linear_width: 12.0,
            },
        ];
        for transform in &transforms {
            for value in [-5000.0, -12.5, -0.25, 0.0, 0.25, 7.0, 1234.5, 262_143.0] {
                let forward = transform.apply(value).expect("forward");
                let back = transform.inverse(forward).expect("inverse");
                assert!(
                    (back - value).abs() <= 1e-9 * value.abs().max(1.0),
                    "{transform:?}: {value} -> {forward} -> {back}"
                );
            }
        }
    }

    #[test]
    fn map_between_re_expresses_values_across_spaces() {
        let log = ChannelTransform::SignedLog10;
        let asinh = ChannelTransform::Asinh { cofactor: 5.0 };
        let in_log = log.apply(999.0).expect("forward");
        let in_asinh = ChannelTransform::map_between(&log, &asinh, in_log).expect("map");
        assert!((in_asinh - (999.0f64 / 5.0).asinh()).abs() < 1e-9);
        assert_eq!(
            ChannelTransform::map_between(&log, &log, 1.234).expect("identity"),
            1.234
        );
    }

    #[test]
    fn transform_json_round_trips() {
        for transform in [
            ChannelTransform::Linear,
            ChannelTransform::SignedLog10,
            ChannelTransform::Asinh { cofactor: 70.0 },
            ChannelTransform::Biexponential {
                width_basis: 100.0,
                positive_decades: 4.0,
                negative_decades: 0.5,
            },
            ChannelTransform::Logicle {
                decades: 4.0,
                linear_width: 10.0,
            },
        ] {
            let parsed =
                ChannelTransform::from_json_value(&transform.to_json_value()).expect("parse");
            assert_eq!(parsed, transform);
        }
    }

    #[test]
    fn biexponential_and_logicle_transforms_are_supported() {
        let mut transforms = BTreeMap::new();
        transforms.insert(
            "FL1".to_string(),
            ChannelTransform::Biexponential {
                width_basis: 150.0,
                positive_decades: 4.5,
                negative_decades: 1.0,
            },
        );
        transforms.insert(
            "FL2".to_string(),
            ChannelTransform::Logicle {
                decades: 4.5,
                linear_width: 12.0,
            },
        );
        let profile = SampleAnalysisProfile {
            compensation_enabled: false,
            transforms,
        };

        let processed =
            apply_sample_analysis(&sample(), None, &profile).expect("transforms succeed");

        assert!(processed.events()[0][0].is_finite());
        assert!(processed.events()[0][1].is_finite());
        assert!(processed.events()[1][0] > processed.events()[0][0]);
        assert!(processed.events()[1][1] > processed.events()[0][1]);
    }

    #[test]
    fn compensation_requires_a_matrix_when_enabled() {
        let profile = SampleAnalysisProfile {
            compensation_enabled: true,
            transforms: BTreeMap::new(),
        };
        let error = apply_sample_analysis(&sample(), None, &profile).expect_err("missing matrix");
        assert_eq!(error, AnalysisError::MissingCompensation);
    }

    #[test]
    fn rejects_non_finite_compensation_values() {
        let matrix = CompensationMatrix {
            source_key: "$SPILLOVER".to_string(),
            dimension: 2,
            parameter_names: vec!["FL1".to_string(), "FL2".to_string()],
            values: vec![1.0, f64::NAN, 0.0, 1.0],
        };
        let profile = SampleAnalysisProfile {
            compensation_enabled: true,
            transforms: BTreeMap::new(),
        };

        let error = apply_sample_analysis(&sample(), Some(&matrix), &profile)
            .expect_err("non-finite compensation should fail");

        assert_eq!(
            error,
            AnalysisError::InvalidCompensation(
                "compensation matrix values must be finite".to_string()
            )
        );
    }

    #[test]
    fn rejects_duplicate_compensation_channels() {
        let matrix = CompensationMatrix {
            source_key: "$SPILLOVER".to_string(),
            dimension: 2,
            parameter_names: vec!["FL1".to_string(), "FL1".to_string()],
            values: vec![1.0, 0.0, 0.0, 1.0],
        };
        let profile = SampleAnalysisProfile {
            compensation_enabled: true,
            transforms: BTreeMap::new(),
        };

        let error = apply_sample_analysis(&sample(), Some(&matrix), &profile)
            .expect_err("duplicate compensation channels should fail");

        assert_eq!(
            error,
            AnalysisError::InvalidCompensation(
                "compensation matrix includes duplicate channel 'FL1'".to_string()
            )
        );
    }

    #[test]
    fn transform_parameters_must_be_positive_and_finite() {
        let error = ChannelTransform::Logicle {
            decades: 4.5,
            linear_width: 0.0,
        }
        .apply(10.0)
        .expect_err("invalid transform");
        assert_eq!(
            error,
            AnalysisError::InvalidTransform(
                "logicle linear width must be a positive finite number".to_string()
            )
        );
    }
}
