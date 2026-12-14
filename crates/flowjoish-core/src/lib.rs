pub mod analysis;
pub mod bitmask;
pub mod command;
pub mod gating;
pub mod hash;
pub mod json;
pub mod stats;
pub mod workspace;

pub use analysis::{
    AnalysisError, ChannelTransform, CompensationMatrix, SampleAnalysisProfile,
    apply_sample_analysis,
};
pub use bitmask::BitMask;
pub use command::{Command, CommandLog, CommandRecord};
pub use gating::{
    GateDefinition, GateShape, GatingError, Point2D, PolygonGate, Population, RangeGate,
    RectangleGate, SampleError, SampleFrame, apply_gate_with_transforms,
};
pub use hash::{StableHasher, stable_hash_bytes, stable_hash_str};
pub use json::{JsonError, JsonValue};
pub use stats::{
    ChannelStats, PopulationStats, StatsError, compute_population_stats,
    compute_population_stats_table,
};
pub use workspace::{ExecutionGraphNode, ReplayEnvironment, ReplayError, WorkspaceState};
