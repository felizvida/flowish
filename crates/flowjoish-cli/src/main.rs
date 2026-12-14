use std::env;
use std::fs;
use std::process::ExitCode;

use flowjoish_core::{Command, CommandLog, JsonValue, Point2D, ReplayEnvironment, SampleFrame};
use flowjoish_fcs::{
    CompensationMatrix, Endianness, FcsAcquisitionMetadata, FcsChannel, FcsFile,
    parse as parse_fcs, parse_data_sets as parse_fcs_data_sets,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args = env::args().collect::<Vec<_>>();
    match args.get(1).map(String::as_str) {
        Some("inspect-fcs") => {
            let path = args
                .get(2)
                .ok_or_else(|| "usage: flowjoish-cli inspect-fcs <path>".to_string())?;
            inspect_fcs(path, false)
        }
        Some("inspect-fcs-json") => {
            let path = args
                .get(2)
                .ok_or_else(|| "usage: flowjoish-cli inspect-fcs-json <path>".to_string())?;
            inspect_fcs(path, true)
        }
        Some("inspect-fcs-datasets") => {
            let path = args
                .get(2)
                .ok_or_else(|| "usage: flowjoish-cli inspect-fcs-datasets <path>".to_string())?;
            inspect_fcs_data_sets(path, false)
        }
        Some("inspect-fcs-datasets-json") => {
            let path = args.get(2).ok_or_else(|| {
                "usage: flowjoish-cli inspect-fcs-datasets-json <path>".to_string()
            })?;
            inspect_fcs_data_sets(path, true)
        }
        Some("demo-replay") => demo_replay(),
        _ => Err("usage: flowjoish-cli <inspect-fcs|inspect-fcs-json|inspect-fcs-datasets|inspect-fcs-datasets-json|demo-replay> [args]".to_string()),
    }
}

fn inspect_fcs(path: &str, as_json: bool) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|error| format!("failed to read {path}: {error}"))?;
    let parsed = parse_fcs(&bytes).map_err(|error| format!("failed to parse FCS: {error}"))?;

    if as_json {
        println!("{}", fcs_report_json(path, &parsed).stringify_canonical());
    } else {
        println!("version: {}", parsed.header.version);
        println!("events: {}", parsed.event_count);
        println!("parameters: {}", parsed.parameter_count);
        println!("data_type: {}", parsed.data_type);
        println!("byte_order: {:?}", parsed.byte_order);
        if let Some(offset) = parsed.next_data_offset {
            println!("next_data_offset: {offset}");
        }
        println!("channels:");
        for channel in &parsed.channels {
            println!(
                "  - P{} {} {}",
                channel.index,
                channel.short_name,
                channel.long_name.as_deref().unwrap_or("")
            );
        }
        if let Some(compensation) = &parsed.compensation {
            println!(
                "compensation: {}x{} via {}",
                compensation.dimension, compensation.dimension, compensation.source_key
            );
        }
        let acquisition_fields = acquisition_text_fields(&parsed.acquisition);
        if !acquisition_fields.is_empty() {
            println!("acquisition:");
            for (label, value) in acquisition_fields {
                println!("  - {label}: {value}");
            }
        }
        println!("metadata keys: {}", parsed.metadata.len());
    }
    Ok(())
}

fn inspect_fcs_data_sets(path: &str, as_json: bool) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|error| format!("failed to read {path}: {error}"))?;
    let parsed = parse_fcs_data_sets(&bytes)
        .map_err(|error| format!("failed to parse FCS data sets: {error}"))?;

    if as_json {
        println!(
            "{}",
            fcs_data_sets_report_json(path, &parsed).stringify_canonical()
        );
    } else {
        println!("data_sets: {}", parsed.len());
        for (index, data_set) in parsed.iter().enumerate() {
            println!(
                "  - #{} offset={} version={} events={} parameters={} next_data_offset={}",
                index + 1,
                data_set.data_set_offset,
                data_set.header.version,
                data_set.event_count,
                data_set.parameter_count,
                data_set
                    .next_data_offset
                    .map(|offset| offset.to_string())
                    .unwrap_or_else(|| "none".to_string())
            );
        }
    }
    Ok(())
}

fn fcs_report_json(path: &str, parsed: &FcsFile) -> JsonValue {
    JsonValue::object([
        ("path", JsonValue::String(path.to_string())),
        (
            "data_set_offset",
            JsonValue::Number(parsed.data_set_offset as f64),
        ),
        ("version", JsonValue::String(parsed.header.version.clone())),
        ("event_count", JsonValue::Number(parsed.event_count as f64)),
        (
            "parameter_count",
            JsonValue::Number(parsed.parameter_count as f64),
        ),
        ("data_type", JsonValue::String(parsed.data_type.to_string())),
        (
            "byte_order",
            JsonValue::String(format_endianness(parsed.byte_order).to_string()),
        ),
        (
            "next_data_offset",
            match parsed.next_data_offset {
                Some(offset) => JsonValue::Number(offset as f64),
                None => JsonValue::Null,
            },
        ),
        (
            "metadata_keys",
            JsonValue::Number(parsed.metadata.len() as f64),
        ),
        (
            "channels",
            JsonValue::Array(parsed.channels.iter().map(channel_json).collect::<Vec<_>>()),
        ),
        (
            "compensation",
            compensation_json(parsed.compensation.as_ref()),
        ),
        ("acquisition", acquisition_json(&parsed.acquisition)),
        ("event_digest", event_digest_json(parsed)),
    ])
}

const EVENT_DIGEST_PREVIEW_ROWS: usize = 5;

/// Compact summary of decoded event values so external harnesses (the real
/// world corpus suite) can cross-check the parser's numbers, not just headers.
fn event_digest_json(parsed: &FcsFile) -> JsonValue {
    let parameter_count = parsed.channels.len();
    let mut sums = vec![0.0f64; parameter_count];
    let mut minimums = vec![f64::INFINITY; parameter_count];
    let mut maximums = vec![f64::NEG_INFINITY; parameter_count];
    for row in &parsed.events {
        for (position, value) in row.iter().enumerate().take(parameter_count) {
            sums[position] += value;
            minimums[position] = minimums[position].min(*value);
            maximums[position] = maximums[position].max(*value);
        }
    }
    let event_count = parsed.events.len();
    let numbers = |values: Vec<f64>| {
        JsonValue::Array(
            values
                .into_iter()
                .map(|value| {
                    if value.is_finite() {
                        JsonValue::Number(value)
                    } else {
                        JsonValue::Null
                    }
                })
                .collect(),
        )
    };
    let means = if event_count == 0 {
        vec![f64::NAN; parameter_count]
    } else {
        sums.iter().map(|sum| sum / event_count as f64).collect()
    };

    JsonValue::object([
        (
            "log_amplified_channels",
            JsonValue::Array(
                parsed
                    .channels
                    .iter()
                    .filter(|channel| channel.uses_log_amplification(parsed.data_type))
                    .map(|channel| JsonValue::Number(channel.index as f64))
                    .collect(),
            ),
        ),
        (
            "preview_events",
            JsonValue::Array(
                parsed
                    .events
                    .iter()
                    .take(EVENT_DIGEST_PREVIEW_ROWS)
                    .map(|row| numbers(row.clone()))
                    .collect(),
            ),
        ),
        ("channel_means", numbers(means)),
        ("channel_minimums", numbers(minimums)),
        ("channel_maximums", numbers(maximums)),
    ])
}

fn fcs_data_sets_report_json(path: &str, parsed: &[FcsFile]) -> JsonValue {
    JsonValue::object([
        ("path", JsonValue::String(path.to_string())),
        ("data_set_count", JsonValue::Number(parsed.len() as f64)),
        (
            "data_sets",
            JsonValue::Array(
                parsed
                    .iter()
                    .enumerate()
                    .map(|(index, data_set)| {
                        let report = fcs_report_json(path, data_set);
                        let mut object = report.as_object().cloned().unwrap_or_default();
                        object.insert(
                            "data_set_index".to_string(),
                            JsonValue::Number(index as f64),
                        );
                        JsonValue::Object(object)
                    })
                    .collect::<Vec<_>>(),
            ),
        ),
    ])
}

fn acquisition_json(acquisition: &FcsAcquisitionMetadata) -> JsonValue {
    JsonValue::object([
        (
            "file_name",
            optional_string_json(acquisition.file_name.as_deref()),
        ),
        ("date", optional_string_json(acquisition.date.as_deref())),
        (
            "begin_time",
            optional_string_json(acquisition.begin_time.as_deref()),
        ),
        (
            "end_time",
            optional_string_json(acquisition.end_time.as_deref()),
        ),
        (
            "cytometer",
            optional_string_json(acquisition.cytometer.as_deref()),
        ),
        (
            "cytometer_serial_number",
            optional_string_json(acquisition.cytometer_serial_number.as_deref()),
        ),
        (
            "source",
            optional_string_json(acquisition.source.as_deref()),
        ),
        (
            "sample_id",
            optional_string_json(acquisition.sample_id.as_deref()),
        ),
        (
            "sample_number",
            optional_string_json(acquisition.sample_number.as_deref()),
        ),
        (
            "experiment",
            optional_string_json(acquisition.experiment.as_deref()),
        ),
        (
            "operator",
            optional_string_json(acquisition.operator.as_deref()),
        ),
        (
            "plate_id",
            optional_string_json(acquisition.plate_id.as_deref()),
        ),
        (
            "well_id",
            optional_string_json(acquisition.well_id.as_deref()),
        ),
    ])
}

fn acquisition_text_fields(acquisition: &FcsAcquisitionMetadata) -> Vec<(&'static str, &str)> {
    [
        ("file", acquisition.file_name.as_deref()),
        ("date", acquisition.date.as_deref()),
        ("begin_time", acquisition.begin_time.as_deref()),
        ("end_time", acquisition.end_time.as_deref()),
        ("cytometer", acquisition.cytometer.as_deref()),
        (
            "cytometer_serial_number",
            acquisition.cytometer_serial_number.as_deref(),
        ),
        ("source", acquisition.source.as_deref()),
        ("sample_id", acquisition.sample_id.as_deref()),
        ("sample_number", acquisition.sample_number.as_deref()),
        ("experiment", acquisition.experiment.as_deref()),
        ("operator", acquisition.operator.as_deref()),
        ("plate_id", acquisition.plate_id.as_deref()),
        ("well_id", acquisition.well_id.as_deref()),
    ]
    .into_iter()
    .filter_map(|(label, value)| value.map(|value| (label, value)))
    .collect()
}

fn optional_string_json(value: Option<&str>) -> JsonValue {
    match value {
        Some(value) => JsonValue::String(value.to_string()),
        None => JsonValue::Null,
    }
}

fn channel_json(channel: &FcsChannel) -> JsonValue {
    JsonValue::object([
        ("index", JsonValue::Number(channel.index as f64)),
        ("short_name", JsonValue::String(channel.short_name.clone())),
        (
            "long_name",
            match &channel.long_name {
                Some(long_name) => JsonValue::String(long_name.clone()),
                None => JsonValue::Null,
            },
        ),
        (
            "bits",
            match channel.bits {
                Some(bits) => JsonValue::Number(bits as f64),
                None => JsonValue::Null,
            },
        ),
        (
            "range",
            match channel.range {
                Some(range) => JsonValue::Number(range as f64),
                None => JsonValue::Null,
            },
        ),
        (
            "amplification",
            match channel.amplification {
                Some(amplification) => JsonValue::object([
                    ("decades", JsonValue::Number(amplification.decades)),
                    ("zero_offset", JsonValue::Number(amplification.zero_offset)),
                ]),
                None => JsonValue::Null,
            },
        ),
        (
            "gain",
            match channel.gain {
                Some(gain) => JsonValue::Number(gain),
                None => JsonValue::Null,
            },
        ),
    ])
}

fn compensation_json(compensation: Option<&CompensationMatrix>) -> JsonValue {
    match compensation {
        Some(compensation) => JsonValue::object([
            (
                "source_key",
                JsonValue::String(compensation.source_key.clone()),
            ),
            (
                "dimension",
                JsonValue::Number(compensation.dimension as f64),
            ),
            (
                "parameter_names",
                JsonValue::Array(
                    compensation
                        .parameter_names
                        .iter()
                        .map(|name| JsonValue::String(name.clone()))
                        .collect::<Vec<_>>(),
                ),
            ),
            (
                "values",
                JsonValue::Array(
                    compensation
                        .values
                        .iter()
                        .copied()
                        .map(JsonValue::Number)
                        .collect::<Vec<_>>(),
                ),
            ),
        ]),
        None => JsonValue::Null,
    }
}

fn format_endianness(endianness: Endianness) -> &'static str {
    match endianness {
        Endianness::Little => "Little",
        Endianness::Big => "Big",
    }
}

fn demo_replay() -> Result<(), String> {
    let sample = SampleFrame::new(
        "demo-sample",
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
    .map_err(|error| error.to_string())?;

    let mut environment = ReplayEnvironment::new();
    environment
        .insert_sample(sample)
        .map_err(|error| error.to_string())?;

    let mut log = CommandLog::new();
    log.append(Command::RectangleGate {
        sample_id: "demo-sample".to_string(),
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
        sample_id: "demo-sample".to_string(),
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

    let state = log
        .replay(&environment)
        .map_err(|error| error.to_string())?;
    println!("command_log_json={}", log.to_json());
    println!("execution_hash={:016x}", state.execution_hash);
    for node in &state.execution_graph {
        let population = state
            .populations
            .get(&node.population_id)
            .ok_or_else(|| "replay graph and populations diverged".to_string())?;
        println!(
            "{} sample={} matched={} hash={:016x}",
            node.population_id, node.sample_id, population.matched_events, node.hash
        );
    }
    Ok(())
}
