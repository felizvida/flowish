use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{self, Display, Formatter};

use crate::analysis::{ChannelTransform, SampleAnalysisProfile};
use crate::command::{CommandError, CommandLog};
use crate::gating::{Population, SampleFrame, apply_gate_with_transforms};
use crate::hash::StableHasher;

#[derive(Clone, Debug, Default)]
pub struct ReplayEnvironment {
    samples: BTreeMap<String, SampleFrame>,
    profiles: BTreeMap<String, SampleAnalysisProfile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionGraphNode {
    pub sequence: u64,
    pub sample_id: String,
    pub population_id: String,
    pub parent_population: Option<String>,
    pub hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceState {
    pub populations: BTreeMap<String, Population>,
    pub execution_graph: Vec<ExecutionGraphNode>,
    pub execution_hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayError {
    DuplicateSample(String),
    MissingSample(String),
    DuplicatePopulation(String),
    UnknownParentPopulation(String),
    ParentPopulationSampleMismatch {
        parent_population: String,
        expected_sample: String,
        found_sample: String,
    },
    InvalidCommand(CommandError),
    InvalidGate(String),
}

impl Display for ReplayError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateSample(sample) => write!(f, "sample '{sample}' already exists"),
            Self::MissingSample(sample) => write!(f, "missing sample '{sample}'"),
            Self::DuplicatePopulation(population) => {
                write!(f, "population '{population}' already exists")
            }
            Self::UnknownParentPopulation(population) => {
                write!(f, "unknown parent population '{population}'")
            }
            Self::ParentPopulationSampleMismatch {
                parent_population,
                expected_sample,
                found_sample,
            } => write!(
                f,
                "parent population '{}' belongs to sample '{}' but '{}' was requested",
                parent_population, found_sample, expected_sample
            ),
            Self::InvalidCommand(error) => Display::fmt(error, f),
            Self::InvalidGate(message) => f.write_str(message),
        }
    }
}

impl Error for ReplayError {}

impl From<CommandError> for ReplayError {
    fn from(value: CommandError) -> Self {
        Self::InvalidCommand(value)
    }
}

impl ReplayEnvironment {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_sample(&mut self, sample: SampleFrame) -> Result<(), ReplayError> {
        let sample_id = sample.sample_id().to_string();
        if self.samples.insert(sample_id.clone(), sample).is_some() {
            return Err(ReplayError::DuplicateSample(sample_id));
        }
        Ok(())
    }

    /// Insert a compensated (untransformed) sample together with its current
    /// analysis profile. Gates bound to explicit transforms ignore the profile;
    /// legacy unbound gates are evaluated in the profile's transforms, which is
    /// how they behaved before transform binding existed.
    pub fn insert_sample_with_profile(
        &mut self,
        sample: SampleFrame,
        profile: SampleAnalysisProfile,
    ) -> Result<(), ReplayError> {
        let sample_id = sample.sample_id().to_string();
        self.insert_sample(sample)?;
        self.profiles.insert(sample_id, profile);
        Ok(())
    }

    pub fn sample(&self, sample_id: &str) -> Option<&SampleFrame> {
        self.samples.get(sample_id)
    }

    /// Transform used for an unbound gate axis on `channel` of `sample_id`.
    pub fn legacy_transform(&self, sample_id: &str, channel: &str) -> ChannelTransform {
        self.profiles
            .get(sample_id)
            .map(|profile| profile.transform_for(channel))
            .unwrap_or(ChannelTransform::Linear)
    }
}

impl CommandLog {
    pub fn replay(&self, environment: &ReplayEnvironment) -> Result<WorkspaceState, ReplayError> {
        let effective_commands = self.effective_commands()?;
        let mut populations: BTreeMap<String, Population> = BTreeMap::new();
        let mut graph = Vec::with_capacity(effective_commands.len());
        let mut execution_hasher = StableHasher::new();

        for effective in effective_commands {
            let sample = environment
                .sample(effective.command.sample_id())
                .ok_or_else(|| {
                    ReplayError::MissingSample(effective.command.sample_id().to_string())
                })?;

            if populations.contains_key(effective.command.population_id()) {
                return Err(ReplayError::DuplicatePopulation(
                    effective.command.population_id().to_string(),
                ));
            }

            let parent_population = match effective.command.parent_population() {
                Some(parent_id) => {
                    let parent = populations.get(parent_id).ok_or_else(|| {
                        ReplayError::UnknownParentPopulation(parent_id.to_string())
                    })?;
                    if parent.sample_id != sample.sample_id() {
                        return Err(ReplayError::ParentPopulationSampleMismatch {
                            parent_population: parent_id.to_string(),
                            expected_sample: sample.sample_id().to_string(),
                            found_sample: parent.sample_id.clone(),
                        });
                    }
                    Some(parent.clone())
                }
                None => None,
            };

            let gate = effective.command.to_gate_definition()?;
            let (bound_x, bound_y) = effective.command.bound_transforms();
            let x_transform = bound_x.cloned().unwrap_or_else(|| {
                environment.legacy_transform(sample.sample_id(), &gate.x_channel)
            });
            let y_transform = bound_y.cloned().unwrap_or_else(|| {
                environment.legacy_transform(sample.sample_id(), &gate.y_channel)
            });
            let mut population = apply_gate_with_transforms(
                sample,
                &gate,
                parent_population.as_ref().map(|parent| &parent.mask),
                &x_transform,
                &y_transform,
            )
            .map_err(|error| ReplayError::InvalidGate(error.to_string()))?;

            let mut node_hasher = StableHasher::new();
            node_hasher.update_u64(sample.fingerprint());
            node_hasher.update_u64(effective.command.stable_hash());
            node_hasher.update_u64(
                parent_population
                    .as_ref()
                    .map(|parent| parent.node_hash)
                    .unwrap_or(0),
            );
            node_hasher.update(&population.mask.to_bytes());
            let node_hash = node_hasher.finish_u64();
            population.node_hash = node_hash;

            execution_hasher.update_u64(effective.sequence);
            execution_hasher.update_u64(node_hash);

            graph.push(ExecutionGraphNode {
                sequence: effective.sequence,
                sample_id: sample.sample_id().to_string(),
                population_id: population.population_id.clone(),
                parent_population: population.parent_population.clone(),
                hash: node_hash,
            });
            populations.insert(population.population_id.clone(), population);
        }

        Ok(WorkspaceState {
            populations,
            execution_graph: graph,
            execution_hash: execution_hasher.finish_u64(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{ReplayEnvironment, ReplayError};
    use crate::analysis::{ChannelTransform, SampleAnalysisProfile};
    use crate::command::{Command, CommandLog};
    use crate::gating::{Point2D, SampleFrame};

    fn sample() -> SampleFrame {
        SampleFrame::new(
            "sample-a",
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
        .expect("valid sample")
    }

    fn profile_with(transform: ChannelTransform) -> SampleAnalysisProfile {
        let mut transforms = BTreeMap::new();
        transforms.insert("FSC-A".to_string(), transform.clone());
        transforms.insert("SSC-A".to_string(), transform);
        SampleAnalysisProfile {
            compensation_enabled: false,
            transforms,
        }
    }

    fn log_space_rectangle(bound: bool) -> CommandLog {
        let transform = bound.then_some(ChannelTransform::SignedLog10);
        let mut log = CommandLog::new();
        // signed_log10 of FSC/SSC 10, 20, 30, 80 is 1.04, 1.32, 1.49, 1.91.
        log.append(Command::RectangleGate {
            sample_id: "sample-a".to_string(),
            population_id: "middle".to_string(),
            parent_population: None,
            x_channel: "FSC-A".to_string(),
            y_channel: "SSC-A".to_string(),
            x_min: 1.2,
            x_max: 1.6,
            y_min: 1.2,
            y_max: 1.6,
            x_transform: transform.clone(),
            y_transform: transform,
        });
        log
    }

    fn matched(log: &CommandLog, profile: SampleAnalysisProfile) -> Vec<usize> {
        let mut environment = ReplayEnvironment::new();
        environment
            .insert_sample_with_profile(sample(), profile)
            .expect("sample insert");
        let state = log.replay(&environment).expect("replay succeeds");
        state
            .populations
            .get("middle")
            .expect("population")
            .mask
            .iter_ones()
            .collect()
    }

    #[test]
    fn bound_gates_ignore_later_display_transform_changes() {
        let log = log_space_rectangle(true);
        for profile in [
            SampleAnalysisProfile::default(),
            profile_with(ChannelTransform::SignedLog10),
            profile_with(ChannelTransform::Asinh { cofactor: 5.0 }),
        ] {
            assert_eq!(matched(&log, profile), vec![1, 2]);
        }
    }

    #[test]
    fn legacy_unbound_gates_follow_the_current_profile() {
        let log = log_space_rectangle(false);
        assert_eq!(
            matched(&log, profile_with(ChannelTransform::SignedLog10)),
            vec![1, 2]
        );
        assert_eq!(
            matched(&log, SampleAnalysisProfile::default()),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn replay_is_deterministic() {
        let mut environment = ReplayEnvironment::new();
        environment.insert_sample(sample()).expect("sample insert");

        let mut log = CommandLog::new();
        log.append(Command::RectangleGate {
            sample_id: "sample-a".to_string(),
            population_id: "lymphocytes".to_string(),
            parent_population: None,
            x_channel: "FSC-A".to_string(),
            y_channel: "SSC-A".to_string(),
            x_min: 0.0,
            x_max: 35.0,
            y_min: 0.0,
            y_max: 35.0,
            x_transform: None,
            y_transform: None,
        });
        log.append(Command::PolygonGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3_cd4".to_string(),
            parent_population: Some("lymphocytes".to_string()),
            x_channel: "CD3".to_string(),
            y_channel: "CD4".to_string(),
            vertices: vec![
                Point2D { x: 0.0, y: 7.0 },
                Point2D { x: 6.0, y: 7.0 },
                Point2D { x: 6.0, y: 10.0 },
                Point2D { x: 0.0, y: 10.0 },
            ],
            x_transform: None,
            y_transform: None,
        });

        let first = log.replay(&environment).expect("replay succeeds");
        let second = CommandLog::from_json(&log.to_json())
            .expect("restore")
            .replay(&environment)
            .expect("replay succeeds");

        assert_eq!(first, second);
        assert_eq!(
            first
                .populations
                .get("cd3_cd4")
                .expect("population")
                .matched_events,
            2
        );
    }

    #[test]
    fn gate_updates_recompute_descendant_populations() {
        let mut environment = ReplayEnvironment::new();
        environment.insert_sample(sample()).expect("sample insert");

        let mut log = CommandLog::new();
        log.append(Command::RectangleGate {
            sample_id: "sample-a".to_string(),
            population_id: "lymphocytes".to_string(),
            parent_population: None,
            x_channel: "FSC-A".to_string(),
            y_channel: "SSC-A".to_string(),
            x_min: 0.0,
            x_max: 35.0,
            y_min: 0.0,
            y_max: 35.0,
            x_transform: None,
            y_transform: None,
        });
        log.append(Command::PolygonGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3_cd4".to_string(),
            parent_population: Some("lymphocytes".to_string()),
            x_channel: "CD3".to_string(),
            y_channel: "CD4".to_string(),
            vertices: vec![
                Point2D { x: 0.0, y: 7.0 },
                Point2D { x: 6.0, y: 7.0 },
                Point2D { x: 6.0, y: 10.0 },
                Point2D { x: 0.0, y: 10.0 },
            ],
            x_transform: None,
            y_transform: None,
        });

        let before = log.replay(&environment).expect("initial replay");
        assert_eq!(
            before
                .populations
                .get("cd3_cd4")
                .expect("child before edit")
                .matched_events,
            2
        );

        log.append(Command::UpdateRectangleGate {
            sample_id: "sample-a".to_string(),
            population_id: "lymphocytes".to_string(),
            x_min: 0.0,
            x_max: 15.0,
            y_min: 0.0,
            y_max: 15.0,
            x_transform: None,
            y_transform: None,
        });
        let after = log.replay(&environment).expect("updated replay");
        assert_eq!(
            after
                .populations
                .get("lymphocytes")
                .expect("parent after edit")
                .matched_events,
            1
        );
        assert_eq!(
            after
                .populations
                .get("cd3_cd4")
                .expect("child after edit")
                .matched_events,
            1
        );
        assert_ne!(before.execution_hash, after.execution_hash);
    }

    #[test]
    fn rejects_unknown_parent_population() {
        let mut environment = ReplayEnvironment::new();
        environment.insert_sample(sample()).expect("sample insert");

        let mut log = CommandLog::new();
        log.append(Command::RectangleGate {
            sample_id: "sample-a".to_string(),
            population_id: "child".to_string(),
            parent_population: Some("missing".to_string()),
            x_channel: "FSC-A".to_string(),
            y_channel: "SSC-A".to_string(),
            x_min: 0.0,
            x_max: 10.0,
            y_min: 0.0,
            y_max: 10.0,
            x_transform: None,
            y_transform: None,
        });

        let error = log.replay(&environment).expect_err("missing parent");
        assert_eq!(
            error,
            ReplayError::UnknownParentPopulation("missing".to_string())
        );
    }
}
