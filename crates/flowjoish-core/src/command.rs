use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{self, Display, Formatter};

use crate::analysis::ChannelTransform;
use crate::gating::{GateDefinition, GateShape, Point2D, PolygonGate, RangeGate, RectangleGate};
use crate::hash::StableHasher;
use crate::json::{JsonError, JsonValue};

/// Gate commands may carry the transform each axis was drawn in
/// (`x_transform` / `y_transform`, or `transform` for range gates). A bound
/// gate is evaluated by applying those transforms to the compensated linear
/// data, so later display-transform changes cannot reinterpret it (the
/// Gating-ML 2.0 / FlowKit model). `None` marks a legacy gate recorded before
/// binding existed; it is evaluated in the sample's current analysis transform.
/// Absent transforms are omitted from JSON, so legacy command hashes are stable.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    RectangleGate {
        sample_id: String,
        population_id: String,
        parent_population: Option<String>,
        x_channel: String,
        y_channel: String,
        x_min: f64,
        x_max: f64,
        y_min: f64,
        y_max: f64,
        x_transform: Option<ChannelTransform>,
        y_transform: Option<ChannelTransform>,
    },
    RangeGate {
        sample_id: String,
        population_id: String,
        parent_population: Option<String>,
        channel: String,
        min: f64,
        max: f64,
        transform: Option<ChannelTransform>,
    },
    PolygonGate {
        sample_id: String,
        population_id: String,
        parent_population: Option<String>,
        x_channel: String,
        y_channel: String,
        vertices: Vec<Point2D>,
        x_transform: Option<ChannelTransform>,
        y_transform: Option<ChannelTransform>,
    },
    /// Coordinates are in the space given by the update's transforms when
    /// present (the gate is re-bound to them), otherwise in the gate's
    /// existing space.
    UpdateRectangleGate {
        sample_id: String,
        population_id: String,
        x_min: f64,
        x_max: f64,
        y_min: f64,
        y_max: f64,
        x_transform: Option<ChannelTransform>,
        y_transform: Option<ChannelTransform>,
    },
    UpdateRangeGate {
        sample_id: String,
        population_id: String,
        min: f64,
        max: f64,
        transform: Option<ChannelTransform>,
    },
    UpdatePolygonGate {
        sample_id: String,
        population_id: String,
        vertices: Vec<Point2D>,
        x_transform: Option<ChannelTransform>,
        y_transform: Option<ChannelTransform>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommandRecord {
    pub sequence: u64,
    pub previous_hash: Option<u64>,
    pub command_hash: u64,
    pub command: Command,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandLog {
    records: Vec<CommandRecord>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectiveCommand {
    pub sequence: u64,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    Json(JsonError),
    MissingField(&'static str),
    InvalidField(&'static str),
    UnknownKind(String),
    InvalidGeometry(String),
    InvalidEdit(String),
    HashMismatch {
        sequence: u64,
        expected: u64,
        found: u64,
    },
}

impl Display for CommandError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => Display::fmt(error, f),
            Self::MissingField(name) => write!(f, "missing field '{name}'"),
            Self::InvalidField(name) => write!(f, "invalid field '{name}'"),
            Self::UnknownKind(kind) => write!(f, "unknown command kind '{kind}'"),
            Self::InvalidGeometry(message) => f.write_str(message),
            Self::InvalidEdit(message) => f.write_str(message),
            Self::HashMismatch {
                sequence,
                expected,
                found,
            } => write!(
                f,
                "hash mismatch at sequence {}: expected {:016x}, found {:016x}",
                sequence, expected, found
            ),
        }
    }
}

impl Error for CommandError {}

impl From<JsonError> for CommandError {
    fn from(value: JsonError) -> Self {
        Self::Json(value)
    }
}

impl Command {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RectangleGate { .. } => "rectangle_gate",
            Self::RangeGate { .. } => "range_gate",
            Self::PolygonGate { .. } => "polygon_gate",
            Self::UpdateRectangleGate { .. } => "update_rectangle_gate",
            Self::UpdateRangeGate { .. } => "update_range_gate",
            Self::UpdatePolygonGate { .. } => "update_polygon_gate",
        }
    }

    pub fn sample_id(&self) -> &str {
        match self {
            Self::RectangleGate { sample_id, .. }
            | Self::RangeGate { sample_id, .. }
            | Self::PolygonGate { sample_id, .. }
            | Self::UpdateRectangleGate { sample_id, .. }
            | Self::UpdateRangeGate { sample_id, .. }
            | Self::UpdatePolygonGate { sample_id, .. } => sample_id,
        }
    }

    pub fn with_sample_id(&self, sample_id: impl Into<String>) -> Self {
        let mut command = self.clone();
        match &mut command {
            Self::RectangleGate { sample_id: id, .. }
            | Self::RangeGate { sample_id: id, .. }
            | Self::PolygonGate { sample_id: id, .. }
            | Self::UpdateRectangleGate { sample_id: id, .. }
            | Self::UpdateRangeGate { sample_id: id, .. }
            | Self::UpdatePolygonGate { sample_id: id, .. } => *id = sample_id.into(),
        }
        command
    }

    /// Channels of a gate-creation command: `(x, Some(y))` for 2D gates and
    /// `(channel, None)` for range gates. `None` for update commands.
    pub fn gate_channels(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::RectangleGate {
                x_channel,
                y_channel,
                ..
            }
            | Self::PolygonGate {
                x_channel,
                y_channel,
                ..
            } => Some((x_channel.as_str(), Some(y_channel.as_str()))),
            Self::RangeGate { channel, .. } => Some((channel.as_str(), None)),
            Self::UpdateRectangleGate { .. }
            | Self::UpdateRangeGate { .. }
            | Self::UpdatePolygonGate { .. } => None,
        }
    }

    /// The transforms this command is bound to: `(x, y)`; range commands
    /// report their transform as `x` and `None` for `y`.
    pub fn bound_transforms(&self) -> (Option<&ChannelTransform>, Option<&ChannelTransform>) {
        match self {
            Self::RectangleGate {
                x_transform,
                y_transform,
                ..
            }
            | Self::PolygonGate {
                x_transform,
                y_transform,
                ..
            }
            | Self::UpdateRectangleGate {
                x_transform,
                y_transform,
                ..
            }
            | Self::UpdatePolygonGate {
                x_transform,
                y_transform,
                ..
            } => (x_transform.as_ref(), y_transform.as_ref()),
            Self::RangeGate { transform, .. } | Self::UpdateRangeGate { transform, .. } => {
                (transform.as_ref(), None)
            }
        }
    }

    /// Fill any unbound axis with the given transforms (`y` is ignored for
    /// range commands). Already-bound axes are left untouched.
    pub fn with_default_transforms(
        &self,
        x: ChannelTransform,
        y: Option<ChannelTransform>,
    ) -> Self {
        let mut command = self.clone();
        match &mut command {
            Self::RectangleGate {
                x_transform,
                y_transform,
                ..
            }
            | Self::PolygonGate {
                x_transform,
                y_transform,
                ..
            }
            | Self::UpdateRectangleGate {
                x_transform,
                y_transform,
                ..
            }
            | Self::UpdatePolygonGate {
                x_transform,
                y_transform,
                ..
            } => {
                if x_transform.is_none() {
                    *x_transform = Some(x);
                }
                if y_transform.is_none() {
                    *y_transform = Some(y.unwrap_or(ChannelTransform::Linear));
                }
            }
            Self::RangeGate { transform, .. } | Self::UpdateRangeGate { transform, .. } => {
                if transform.is_none() {
                    *transform = Some(x);
                }
            }
        }
        command
    }

    pub fn population_id(&self) -> &str {
        match self {
            Self::RectangleGate { population_id, .. }
            | Self::RangeGate { population_id, .. }
            | Self::PolygonGate { population_id, .. }
            | Self::UpdateRectangleGate { population_id, .. }
            | Self::UpdateRangeGate { population_id, .. }
            | Self::UpdatePolygonGate { population_id, .. } => population_id,
        }
    }

    pub fn parent_population(&self) -> Option<&str> {
        match self {
            Self::RectangleGate {
                parent_population, ..
            }
            | Self::RangeGate {
                parent_population, ..
            }
            | Self::PolygonGate {
                parent_population, ..
            } => parent_population.as_deref(),
            Self::UpdateRectangleGate { .. }
            | Self::UpdateRangeGate { .. }
            | Self::UpdatePolygonGate { .. } => None,
        }
    }

    pub fn to_gate_definition(&self) -> Result<GateDefinition, CommandError> {
        match self {
            Self::RectangleGate {
                population_id,
                parent_population,
                x_channel,
                y_channel,
                x_min,
                x_max,
                y_min,
                y_max,
                ..
            } => Ok(GateDefinition {
                population_id: population_id.clone(),
                parent_population: parent_population.clone(),
                x_channel: x_channel.clone(),
                y_channel: y_channel.clone(),
                shape: GateShape::Rectangle(
                    RectangleGate::new(*x_min, *x_max, *y_min, *y_max)
                        .map_err(|error| CommandError::InvalidGeometry(error.to_string()))?,
                ),
            }),
            Self::RangeGate {
                population_id,
                parent_population,
                channel,
                min,
                max,
                ..
            } => Ok(GateDefinition {
                population_id: population_id.clone(),
                parent_population: parent_population.clone(),
                x_channel: channel.clone(),
                y_channel: channel.clone(),
                shape: GateShape::Range(
                    RangeGate::new(*min, *max)
                        .map_err(|error| CommandError::InvalidGeometry(error.to_string()))?,
                ),
            }),
            Self::PolygonGate {
                population_id,
                parent_population,
                x_channel,
                y_channel,
                vertices,
                ..
            } => Ok(GateDefinition {
                population_id: population_id.clone(),
                parent_population: parent_population.clone(),
                x_channel: x_channel.clone(),
                y_channel: y_channel.clone(),
                shape: GateShape::Polygon(
                    PolygonGate::new(vertices.clone())
                        .map_err(|error| CommandError::InvalidGeometry(error.to_string()))?,
                ),
            }),
            Self::UpdateRectangleGate { .. }
            | Self::UpdateRangeGate { .. }
            | Self::UpdatePolygonGate { .. } => Err(CommandError::InvalidEdit(
                "gate update commands cannot be converted to standalone gate definitions"
                    .to_string(),
            )),
        }
    }

    pub fn stable_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        hasher.update_str(&self.to_json_value().stringify_canonical());
        hasher.finish_u64()
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut entries: Vec<(&'static str, JsonValue)> = vec![
            ("kind", JsonValue::String(self.kind().to_string())),
            ("sample_id", JsonValue::String(self.sample_id().to_string())),
            (
                "population_id",
                JsonValue::String(self.population_id().to_string()),
            ),
        ];
        match self {
            Self::RectangleGate {
                parent_population,
                x_channel,
                y_channel,
                x_min,
                x_max,
                y_min,
                y_max,
                ..
            } => {
                entries.push((
                    "parent_population",
                    option_to_json(parent_population.as_ref()),
                ));
                entries.push(("x_channel", JsonValue::String(x_channel.clone())));
                entries.push(("y_channel", JsonValue::String(y_channel.clone())));
                entries.push(("x_min", JsonValue::Number(*x_min)));
                entries.push(("x_max", JsonValue::Number(*x_max)));
                entries.push(("y_min", JsonValue::Number(*y_min)));
                entries.push(("y_max", JsonValue::Number(*y_max)));
            }
            Self::RangeGate {
                parent_population,
                channel,
                min,
                max,
                ..
            } => {
                entries.push((
                    "parent_population",
                    option_to_json(parent_population.as_ref()),
                ));
                entries.push(("channel", JsonValue::String(channel.clone())));
                entries.push(("min", JsonValue::Number(*min)));
                entries.push(("max", JsonValue::Number(*max)));
            }
            Self::PolygonGate {
                parent_population,
                x_channel,
                y_channel,
                vertices,
                ..
            } => {
                entries.push((
                    "parent_population",
                    option_to_json(parent_population.as_ref()),
                ));
                entries.push(("x_channel", JsonValue::String(x_channel.clone())));
                entries.push(("y_channel", JsonValue::String(y_channel.clone())));
                entries.push(("vertices", vertices_to_json(vertices)));
            }
            Self::UpdateRectangleGate {
                x_min,
                x_max,
                y_min,
                y_max,
                ..
            } => {
                entries.push(("x_min", JsonValue::Number(*x_min)));
                entries.push(("x_max", JsonValue::Number(*x_max)));
                entries.push(("y_min", JsonValue::Number(*y_min)));
                entries.push(("y_max", JsonValue::Number(*y_max)));
            }
            Self::UpdateRangeGate { min, max, .. } => {
                entries.push(("min", JsonValue::Number(*min)));
                entries.push(("max", JsonValue::Number(*max)));
            }
            Self::UpdatePolygonGate { vertices, .. } => {
                entries.push(("vertices", vertices_to_json(vertices)));
            }
        }

        // Transforms are only written when bound so that legacy commands keep
        // their original canonical JSON and therefore their stable hashes.
        match self {
            Self::RangeGate { transform, .. } | Self::UpdateRangeGate { transform, .. } => {
                if let Some(transform) = transform {
                    entries.push(("transform", transform.to_json_value()));
                }
            }
            _ => {
                let (x_transform, y_transform) = self.bound_transforms();
                if let Some(transform) = x_transform {
                    entries.push(("x_transform", transform.to_json_value()));
                }
                if let Some(transform) = y_transform {
                    entries.push(("y_transform", transform.to_json_value()));
                }
            }
        }

        JsonValue::object(entries)
    }

    pub fn from_json_value(value: &JsonValue) -> Result<Self, CommandError> {
        let kind = required_string(value, "kind")?;
        match kind {
            "rectangle_gate" => Ok(Self::RectangleGate {
                sample_id: required_string(value, "sample_id")?.to_string(),
                population_id: required_string(value, "population_id")?.to_string(),
                parent_population: optional_string(value, "parent_population")?,
                x_channel: required_string(value, "x_channel")?.to_string(),
                y_channel: required_string(value, "y_channel")?.to_string(),
                x_min: required_number(value, "x_min")?,
                x_max: required_number(value, "x_max")?,
                y_min: required_number(value, "y_min")?,
                y_max: required_number(value, "y_max")?,
                x_transform: optional_transform(value, "x_transform")?,
                y_transform: optional_transform(value, "y_transform")?,
            }),
            "range_gate" => Ok(Self::RangeGate {
                sample_id: required_string(value, "sample_id")?.to_string(),
                population_id: required_string(value, "population_id")?.to_string(),
                parent_population: optional_string(value, "parent_population")?,
                channel: required_string(value, "channel")?.to_string(),
                min: required_number(value, "min")?,
                max: required_number(value, "max")?,
                transform: optional_transform(value, "transform")?,
            }),
            "polygon_gate" => Ok(Self::PolygonGate {
                sample_id: required_string(value, "sample_id")?.to_string(),
                population_id: required_string(value, "population_id")?.to_string(),
                parent_population: optional_string(value, "parent_population")?,
                x_channel: required_string(value, "x_channel")?.to_string(),
                y_channel: required_string(value, "y_channel")?.to_string(),
                vertices: required_vertices(value, "vertices")?,
                x_transform: optional_transform(value, "x_transform")?,
                y_transform: optional_transform(value, "y_transform")?,
            }),
            "update_rectangle_gate" => Ok(Self::UpdateRectangleGate {
                sample_id: required_string(value, "sample_id")?.to_string(),
                population_id: required_string(value, "population_id")?.to_string(),
                x_min: required_number(value, "x_min")?,
                x_max: required_number(value, "x_max")?,
                y_min: required_number(value, "y_min")?,
                y_max: required_number(value, "y_max")?,
                x_transform: optional_transform(value, "x_transform")?,
                y_transform: optional_transform(value, "y_transform")?,
            }),
            "update_range_gate" => Ok(Self::UpdateRangeGate {
                sample_id: required_string(value, "sample_id")?.to_string(),
                population_id: required_string(value, "population_id")?.to_string(),
                min: required_number(value, "min")?,
                max: required_number(value, "max")?,
                transform: optional_transform(value, "transform")?,
            }),
            "update_polygon_gate" => Ok(Self::UpdatePolygonGate {
                sample_id: required_string(value, "sample_id")?.to_string(),
                population_id: required_string(value, "population_id")?.to_string(),
                vertices: required_vertices(value, "vertices")?,
                x_transform: optional_transform(value, "x_transform")?,
                y_transform: optional_transform(value, "y_transform")?,
            }),
            other => Err(CommandError::UnknownKind(other.to_string())),
        }
    }
}

impl CommandLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn records(&self) -> &[CommandRecord] {
        &self.records
    }

    pub fn append(&mut self, command: Command) -> &CommandRecord {
        let sequence = self.records.len() as u64 + 1;
        let previous_hash = self.records.last().map(|record| record.command_hash);
        let command_hash = command.stable_hash();
        self.records.push(CommandRecord {
            sequence,
            previous_hash,
            command_hash,
            command,
        });
        self.records.last().expect("record was just pushed")
    }

    pub fn effective_commands(&self) -> Result<Vec<EffectiveCommand>, CommandError> {
        let mut commands = Vec::<EffectiveCommand>::new();
        let mut indices = BTreeMap::<String, usize>::new();

        for record in &self.records {
            match &record.command {
                Command::RectangleGate { population_id, .. }
                | Command::RangeGate { population_id, .. }
                | Command::PolygonGate { population_id, .. } => {
                    if indices.contains_key(population_id) {
                        return Err(CommandError::InvalidEdit(format!(
                            "population '{population_id}' already exists"
                        )));
                    }
                    indices.insert(population_id.clone(), commands.len());
                    commands.push(EffectiveCommand {
                        sequence: record.sequence,
                        command: record.command.clone(),
                    });
                }
                Command::UpdateRectangleGate { population_id, .. }
                | Command::UpdateRangeGate { population_id, .. }
                | Command::UpdatePolygonGate { population_id, .. } => {
                    let index = indices.get(population_id).copied().ok_or_else(|| {
                        CommandError::InvalidEdit(format!(
                            "cannot update unknown population '{population_id}'"
                        ))
                    })?;
                    commands[index].command =
                        apply_gate_update(&commands[index].command, &record.command)?;
                }
            }
        }

        Ok(commands)
    }

    /// Bind any unbound axis of `command` (a new gate or a gate update about to
    /// be appended to this log) to the transform `resolve` reports for its
    /// channel. Updates look up their channels from the gate they edit.
    pub fn bind_command_transforms(
        &self,
        command: Command,
        resolve: impl Fn(&str) -> ChannelTransform,
    ) -> Result<Command, CommandError> {
        let (x_channel, y_channel) = match command.gate_channels() {
            Some((x, y)) => (x.to_string(), y.map(str::to_string)),
            None => {
                let effective = self.effective_commands()?;
                let target = effective
                    .iter()
                    .find(|entry| entry.command.population_id() == command.population_id())
                    .ok_or_else(|| {
                        CommandError::InvalidEdit(format!(
                            "cannot update unknown population '{}'",
                            command.population_id()
                        ))
                    })?;
                let (x, y) = target
                    .command
                    .gate_channels()
                    .expect("effective commands are gate-creation commands");
                (x.to_string(), y.map(str::to_string))
            }
        };
        let x = resolve(&x_channel);
        let y = y_channel.as_deref().map(&resolve);
        Ok(command.with_default_transforms(x, y))
    }

    pub fn pop(&mut self) -> Option<CommandRecord> {
        self.records.pop()
    }

    pub fn execution_hash(&self) -> u64 {
        let mut hasher = StableHasher::new();
        for record in &self.records {
            hasher.update_u64(record.sequence);
            hasher.update_u64(record.previous_hash.unwrap_or(0));
            hasher.update_u64(record.command_hash);
        }
        hasher.finish_u64()
    }

    pub fn to_json(&self) -> String {
        JsonValue::Array(
            self.records
                .iter()
                .map(CommandRecord::to_json_value)
                .collect(),
        )
        .stringify_canonical()
    }

    pub fn from_json(input: &str) -> Result<Self, CommandError> {
        let parsed = JsonValue::parse(input)?;
        let records = parsed
            .as_array()
            .ok_or(CommandError::InvalidField("records"))?
            .iter()
            .map(CommandRecord::from_json_value)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { records })
    }
}

impl CommandRecord {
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
                "command_hash",
                JsonValue::String(format!("{:016x}", self.command_hash)),
            ),
            ("command", self.command.to_json_value()),
        ])
    }

    fn from_json_value(value: &JsonValue) -> Result<Self, CommandError> {
        let sequence = value
            .get("sequence")
            .and_then(JsonValue::as_u64)
            .ok_or(CommandError::MissingField("sequence"))?;
        let previous_hash = match value.get("previous_hash") {
            Some(JsonValue::Null) | None => None,
            Some(JsonValue::String(hex)) => Some(parse_hex_hash(hex, "previous_hash")?),
            _ => return Err(CommandError::InvalidField("previous_hash")),
        };
        let found_hash = value
            .get("command_hash")
            .and_then(JsonValue::as_str)
            .ok_or(CommandError::MissingField("command_hash"))
            .and_then(|hash| parse_hex_hash(hash, "command_hash"))?;
        let command_value = value
            .get("command")
            .ok_or(CommandError::MissingField("command"))?;
        let command = Command::from_json_value(command_value)?;
        let expected_hash = command.stable_hash();
        if expected_hash != found_hash {
            return Err(CommandError::HashMismatch {
                sequence,
                expected: expected_hash,
                found: found_hash,
            });
        }

        Ok(Self {
            sequence,
            previous_hash,
            command_hash: found_hash,
            command,
        })
    }
}

fn option_to_json(value: Option<&String>) -> JsonValue {
    match value {
        Some(value) => JsonValue::String(value.clone()),
        None => JsonValue::Null,
    }
}

fn required_string<'a>(value: &'a JsonValue, field: &'static str) -> Result<&'a str, CommandError> {
    value
        .get(field)
        .and_then(JsonValue::as_str)
        .ok_or(CommandError::MissingField(field))
}

fn optional_string(value: &JsonValue, field: &'static str) -> Result<Option<String>, CommandError> {
    match value.get(field) {
        Some(JsonValue::Null) | None => Ok(None),
        Some(JsonValue::String(text)) => Ok(Some(text.clone())),
        _ => Err(CommandError::InvalidField(field)),
    }
}

fn required_number(value: &JsonValue, field: &'static str) -> Result<f64, CommandError> {
    value
        .get(field)
        .and_then(JsonValue::as_f64)
        .ok_or(CommandError::MissingField(field))
}

fn optional_transform(
    value: &JsonValue,
    field: &'static str,
) -> Result<Option<ChannelTransform>, CommandError> {
    match value.get(field) {
        Some(JsonValue::Null) | None => Ok(None),
        Some(transform) => ChannelTransform::from_json_value(transform)
            .map(Some)
            .map_err(|_| CommandError::InvalidField(field)),
    }
}

fn vertices_to_json(vertices: &[Point2D]) -> JsonValue {
    JsonValue::Array(
        vertices
            .iter()
            .map(|vertex| {
                JsonValue::object([
                    ("x", JsonValue::Number(vertex.x)),
                    ("y", JsonValue::Number(vertex.y)),
                ])
            })
            .collect(),
    )
}

fn required_vertices(value: &JsonValue, field: &'static str) -> Result<Vec<Point2D>, CommandError> {
    let vertices = value
        .get(field)
        .and_then(JsonValue::as_array)
        .ok_or(CommandError::MissingField(field))?;
    vertices
        .iter()
        .map(|vertex| {
            let x = vertex
                .get("x")
                .and_then(JsonValue::as_f64)
                .ok_or(CommandError::InvalidField("vertices.x"))?;
            let y = vertex
                .get("y")
                .and_then(JsonValue::as_f64)
                .ok_or(CommandError::InvalidField("vertices.y"))?;
            Ok(Point2D { x, y })
        })
        .collect()
}

fn apply_gate_update(existing: &Command, update: &Command) -> Result<Command, CommandError> {
    if existing.sample_id() != update.sample_id() {
        return Err(CommandError::InvalidEdit(format!(
            "gate update for population '{}' belongs to sample '{}' instead of '{}'",
            existing.population_id(),
            update.sample_id(),
            existing.sample_id()
        )));
    }

    // An update that carries transforms re-binds the gate to that space (its
    // coordinates were produced there); otherwise the existing binding stays.
    fn rebind(
        updated: &Option<ChannelTransform>,
        existing: &Option<ChannelTransform>,
    ) -> Option<ChannelTransform> {
        updated.clone().or_else(|| existing.clone())
    }

    match (existing, update) {
        (
            Command::RectangleGate {
                sample_id,
                population_id,
                parent_population,
                x_channel,
                y_channel,
                x_transform: existing_x,
                y_transform: existing_y,
                ..
            },
            Command::UpdateRectangleGate {
                x_min,
                x_max,
                y_min,
                y_max,
                x_transform,
                y_transform,
                ..
            },
        ) => Ok(Command::RectangleGate {
            sample_id: sample_id.clone(),
            population_id: population_id.clone(),
            parent_population: parent_population.clone(),
            x_channel: x_channel.clone(),
            y_channel: y_channel.clone(),
            x_min: *x_min,
            x_max: *x_max,
            y_min: *y_min,
            y_max: *y_max,
            x_transform: rebind(x_transform, existing_x),
            y_transform: rebind(y_transform, existing_y),
        }),
        (
            Command::RangeGate {
                sample_id,
                population_id,
                parent_population,
                channel,
                transform: existing_transform,
                ..
            },
            Command::UpdateRangeGate {
                min,
                max,
                transform,
                ..
            },
        ) => Ok(Command::RangeGate {
            sample_id: sample_id.clone(),
            population_id: population_id.clone(),
            parent_population: parent_population.clone(),
            channel: channel.clone(),
            min: *min,
            max: *max,
            transform: rebind(transform, existing_transform),
        }),
        (
            Command::PolygonGate {
                sample_id,
                population_id,
                parent_population,
                x_channel,
                y_channel,
                x_transform: existing_x,
                y_transform: existing_y,
                ..
            },
            Command::UpdatePolygonGate {
                vertices,
                x_transform,
                y_transform,
                ..
            },
        ) => Ok(Command::PolygonGate {
            sample_id: sample_id.clone(),
            population_id: population_id.clone(),
            parent_population: parent_population.clone(),
            x_channel: x_channel.clone(),
            y_channel: y_channel.clone(),
            vertices: vertices.clone(),
            x_transform: rebind(x_transform, existing_x),
            y_transform: rebind(y_transform, existing_y),
        }),
        _ => Err(CommandError::InvalidEdit(format!(
            "gate update kind '{}' does not match existing population '{}'",
            update.kind(),
            existing.population_id()
        ))),
    }
}

fn parse_hex_hash(value: &str, field: &'static str) -> Result<u64, CommandError> {
    u64::from_str_radix(value, 16).map_err(|_| CommandError::InvalidField(field))
}

#[cfg(test)]
mod tests {
    use super::{Command, CommandLog};
    use crate::analysis::ChannelTransform;
    use crate::gating::Point2D;
    use crate::json::JsonValue;

    fn legacy_rectangle_json() -> &'static str {
        r#"{"kind":"rectangle_gate","parent_population":null,"population_id":"lymph","sample_id":"sample-a","x_channel":"FSC-A","x_max":35,"x_min":0,"y_channel":"SSC-A","y_max":35,"y_min":0}"#
    }

    #[test]
    fn legacy_commands_without_transforms_keep_their_canonical_json() {
        let parsed =
            Command::from_json_value(&JsonValue::parse(legacy_rectangle_json()).expect("json"))
                .expect("legacy command parses");
        assert_eq!(parsed.bound_transforms(), (None, None));
        // Canonical JSON (and therefore the stable hash) is unchanged.
        assert_eq!(
            parsed.to_json_value().stringify_canonical(),
            legacy_rectangle_json()
        );
    }

    #[test]
    fn bound_transforms_round_trip_and_change_the_hash() {
        let legacy =
            Command::from_json_value(&JsonValue::parse(legacy_rectangle_json()).expect("json"))
                .expect("legacy command parses");
        let bound = legacy.with_default_transforms(
            ChannelTransform::Asinh { cofactor: 150.0 },
            Some(ChannelTransform::SignedLog10),
        );
        assert_eq!(
            bound.bound_transforms(),
            (
                Some(&ChannelTransform::Asinh { cofactor: 150.0 }),
                Some(&ChannelTransform::SignedLog10)
            )
        );
        let restored = Command::from_json_value(&bound.to_json_value()).expect("restore");
        assert_eq!(restored, bound);
        assert_ne!(bound.stable_hash(), legacy.stable_hash());
        // Already-bound axes are never overwritten.
        assert_eq!(
            bound.with_default_transforms(ChannelTransform::Linear, Some(ChannelTransform::Linear)),
            bound
        );
    }

    #[test]
    fn updates_bind_to_their_gate_channels_and_rebind_the_gate() {
        let mut log = CommandLog::new();
        log.append(Command::RangeGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3_high".to_string(),
            parent_population: None,
            channel: "CD3".to_string(),
            min: 1.0,
            max: 2.0,
            transform: Some(ChannelTransform::SignedLog10),
        });

        let update = Command::UpdateRangeGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3_high".to_string(),
            min: 3.0,
            max: 4.0,
            transform: None,
        };
        let bound = log
            .bind_command_transforms(update, |channel| {
                assert_eq!(channel, "CD3");
                ChannelTransform::Asinh { cofactor: 5.0 }
            })
            .expect("bind update");
        log.append(bound);

        let effective = log.effective_commands().expect("effective");
        assert_eq!(
            effective[0].command,
            Command::RangeGate {
                sample_id: "sample-a".to_string(),
                population_id: "cd3_high".to_string(),
                parent_population: None,
                channel: "CD3".to_string(),
                min: 3.0,
                max: 4.0,
                transform: Some(ChannelTransform::Asinh { cofactor: 5.0 }),
            }
        );
    }

    #[test]
    fn round_trips_command_logs_through_json() {
        let mut log = CommandLog::new();
        log.append(Command::RectangleGate {
            sample_id: "sample-a".to_string(),
            population_id: "lymphocytes".to_string(),
            parent_population: None,
            x_channel: "FSC-A".to_string(),
            y_channel: "SSC-A".to_string(),
            x_min: 0.0,
            x_max: 10.0,
            y_min: 1.0,
            y_max: 11.0,
            x_transform: None,
            y_transform: None,
        });
        log.append(Command::RangeGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3_high".to_string(),
            parent_population: Some("lymphocytes".to_string()),
            channel: "CD3".to_string(),
            min: 5.0,
            max: 100.0,
            transform: None,
        });
        log.append(Command::PolygonGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3".to_string(),
            parent_population: Some("cd3_high".to_string()),
            x_channel: "CD3".to_string(),
            y_channel: "CD4".to_string(),
            vertices: vec![
                Point2D { x: 0.0, y: 0.0 },
                Point2D { x: 10.0, y: 0.0 },
                Point2D { x: 10.0, y: 10.0 },
            ],
            x_transform: None,
            y_transform: None,
        });
        log.append(Command::UpdateRangeGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3_high".to_string(),
            min: 7.0,
            max: 90.0,
            transform: None,
        });
        log.append(Command::UpdatePolygonGate {
            sample_id: "sample-a".to_string(),
            population_id: "cd3".to_string(),
            vertices: vec![
                Point2D { x: 1.0, y: 1.0 },
                Point2D { x: 9.0, y: 1.0 },
                Point2D { x: 9.0, y: 9.0 },
            ],
            x_transform: None,
            y_transform: None,
        });

        let json = log.to_json();
        let restored = CommandLog::from_json(&json).expect("log is valid json");
        assert_eq!(restored, log);
        assert_eq!(restored.execution_hash(), log.execution_hash());

        let effective = restored
            .effective_commands()
            .expect("updates fold into effective commands");
        assert_eq!(effective.len(), 3);
        assert!(matches!(
            effective[1].command,
            Command::RangeGate {
                min: 7.0,
                max: 90.0,
                ..
            }
        ));
    }

    #[test]
    fn pop_returns_last_record_and_updates_execution_hash() {
        let mut log = CommandLog::new();
        log.append(Command::RectangleGate {
            sample_id: "sample-a".to_string(),
            population_id: "root".to_string(),
            parent_population: None,
            x_channel: "FSC-A".to_string(),
            y_channel: "SSC-A".to_string(),
            x_min: 0.0,
            x_max: 10.0,
            y_min: 0.0,
            y_max: 10.0,
            x_transform: None,
            y_transform: None,
        });
        log.append(Command::PolygonGate {
            sample_id: "sample-a".to_string(),
            population_id: "child".to_string(),
            parent_population: Some("root".to_string()),
            x_channel: "CD3".to_string(),
            y_channel: "CD4".to_string(),
            vertices: vec![
                Point2D { x: 0.0, y: 0.0 },
                Point2D { x: 10.0, y: 0.0 },
                Point2D { x: 10.0, y: 10.0 },
            ],
            x_transform: None,
            y_transform: None,
        });

        let hash_before_pop = log.execution_hash();
        let popped = log.pop().expect("record exists");
        assert_eq!(popped.sequence, 2);
        assert_eq!(popped.command.population_id(), "child");
        assert_eq!(log.len(), 1);
        assert_ne!(log.execution_hash(), hash_before_pop);
        assert!(log.pop().is_some());
        assert!(log.pop().is_none());
    }
}
