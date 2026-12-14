use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use flowjoish_core::JsonValue;

#[test]
fn inspect_fcs_json_emits_structured_output() {
    let path = unique_temp_path("inspect-fcs-json");
    fs::write(
        &path,
        build_test_fcs(
            vec!["FSC-A", "SSC-A"],
            vec![vec![1.0, 2.0], vec![3.0, 4.0]],
            vec![
                ("SPILLOVER", "2,FSC-A,SSC-A,1,0.1,0.2,1"),
                ("$P1E", "4.5,1"),
                ("$P1G", "2.25"),
                ("$FIL", "specimen-a.fcs"),
                ("$DATE", "2026-03-20"),
                ("$BTIM", "10:11:12"),
                ("$ETIM", "10:22:33"),
                ("$CYT", "BD LSRFortessa"),
                ("$CYTSN", "SN-42"),
                ("$SRC", "PBMC"),
                ("$SAMPLEID", "donor-7"),
                ("$SMNO", "A001"),
                ("$EXP", "activation-panel"),
                ("$OP", "Dr. Example"),
                ("$PLATEID", "Plate-1"),
                ("$WELLID", "B07"),
            ],
        ),
    )
    .expect("write temp fcs file");

    let output = Command::new(env!("CARGO_BIN_EXE_flowjoish-cli"))
        .args(["inspect-fcs-json", path.to_str().expect("utf8 path")])
        .output()
        .expect("run flowjoish-cli");

    let _ = fs::remove_file(&path);

    assert!(
        output.status.success(),
        "expected success, stderr was {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let parsed = JsonValue::parse(stdout.trim()).expect("valid canonical json");

    assert_eq!(
        parsed.get("version").and_then(JsonValue::as_str),
        Some("FCS3.1")
    );
    assert_eq!(
        parsed.get("event_count").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        parsed.get("parameter_count").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        parsed.get("data_type").and_then(JsonValue::as_str),
        Some("F")
    );
    assert_eq!(
        parsed.get("byte_order").and_then(JsonValue::as_str),
        Some("Little")
    );
    assert_eq!(
        parsed.get("data_set_offset").and_then(JsonValue::as_u64),
        Some(0)
    );
    assert!(matches!(
        parsed.get("next_data_offset"),
        Some(JsonValue::Null)
    ));

    let compensation = parsed
        .get("compensation")
        .and_then(JsonValue::as_object)
        .expect("compensation object");
    assert_eq!(
        compensation.get("source_key").and_then(JsonValue::as_str),
        Some("SPILLOVER")
    );
    assert_eq!(
        compensation.get("dimension").and_then(JsonValue::as_u64),
        Some(2)
    );

    // Float data: $P1E is reported but not applied, so values are unchanged.
    let digest = parsed
        .get("event_digest")
        .and_then(JsonValue::as_object)
        .expect("event digest object");
    let as_numbers = |value: &JsonValue| {
        value
            .as_array()
            .expect("number array")
            .iter()
            .map(|entry| entry.as_f64().expect("number"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        digest
            .get("log_amplified_channels")
            .and_then(JsonValue::as_array)
            .map(|values| values.len()),
        Some(0)
    );
    let preview = digest
        .get("preview_events")
        .and_then(JsonValue::as_array)
        .expect("preview events");
    assert_eq!(
        preview.iter().map(as_numbers).collect::<Vec<_>>(),
        vec![vec![1.0, 2.0], vec![3.0, 4.0]]
    );
    assert_eq!(
        as_numbers(digest.get("channel_means").expect("means")),
        vec![2.0, 3.0]
    );
    assert_eq!(
        as_numbers(digest.get("channel_minimums").expect("minimums")),
        vec![1.0, 2.0]
    );
    assert_eq!(
        as_numbers(digest.get("channel_maximums").expect("maximums")),
        vec![3.0, 4.0]
    );

    let acquisition = parsed
        .get("acquisition")
        .and_then(JsonValue::as_object)
        .expect("acquisition object");
    assert_eq!(
        acquisition.get("file_name").and_then(JsonValue::as_str),
        Some("specimen-a.fcs")
    );
    assert_eq!(
        acquisition.get("date").and_then(JsonValue::as_str),
        Some("2026-03-20")
    );
    assert_eq!(
        acquisition.get("begin_time").and_then(JsonValue::as_str),
        Some("10:11:12")
    );
    assert_eq!(
        acquisition.get("end_time").and_then(JsonValue::as_str),
        Some("10:22:33")
    );
    assert_eq!(
        acquisition.get("cytometer").and_then(JsonValue::as_str),
        Some("BD LSRFortessa")
    );
    assert_eq!(
        acquisition
            .get("cytometer_serial_number")
            .and_then(JsonValue::as_str),
        Some("SN-42")
    );
    assert_eq!(
        acquisition.get("source").and_then(JsonValue::as_str),
        Some("PBMC")
    );
    assert_eq!(
        acquisition.get("sample_id").and_then(JsonValue::as_str),
        Some("donor-7")
    );
    assert_eq!(
        acquisition.get("sample_number").and_then(JsonValue::as_str),
        Some("A001")
    );
    assert_eq!(
        acquisition.get("experiment").and_then(JsonValue::as_str),
        Some("activation-panel")
    );
    assert_eq!(
        acquisition.get("operator").and_then(JsonValue::as_str),
        Some("Dr. Example")
    );
    assert_eq!(
        acquisition.get("plate_id").and_then(JsonValue::as_str),
        Some("Plate-1")
    );
    assert_eq!(
        acquisition.get("well_id").and_then(JsonValue::as_str),
        Some("B07")
    );

    let channels = parsed
        .get("channels")
        .and_then(JsonValue::as_array)
        .expect("channels array");
    let first_channel = channels[0].as_object().expect("first channel object");
    let amplification = first_channel
        .get("amplification")
        .and_then(JsonValue::as_object)
        .expect("amplification object");
    assert_eq!(
        amplification.get("decades").and_then(JsonValue::as_f64),
        Some(4.5)
    );
    assert_eq!(
        amplification.get("zero_offset").and_then(JsonValue::as_f64),
        Some(1.0)
    );
    assert_eq!(
        first_channel.get("gain").and_then(JsonValue::as_f64),
        Some(2.25)
    );
}

#[test]
fn inspect_fcs_datasets_json_emits_chained_data_sets() {
    let path = unique_temp_path("inspect-fcs-datasets-json");
    let (bytes, second_offset) = build_chained_test_fcs();
    fs::write(&path, bytes).expect("write temp chained fcs file");

    let output = Command::new(env!("CARGO_BIN_EXE_flowjoish-cli"))
        .args([
            "inspect-fcs-datasets-json",
            path.to_str().expect("utf8 path"),
        ])
        .output()
        .expect("run flowjoish-cli");

    let _ = fs::remove_file(&path);

    assert!(
        output.status.success(),
        "expected success, stderr was {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let parsed = JsonValue::parse(stdout.trim()).expect("valid canonical json");
    assert_eq!(
        parsed.get("data_set_count").and_then(JsonValue::as_u64),
        Some(2)
    );

    let data_sets = parsed
        .get("data_sets")
        .and_then(JsonValue::as_array)
        .expect("data set array");
    assert_eq!(
        data_sets[0]
            .get("data_set_offset")
            .and_then(JsonValue::as_u64),
        Some(0)
    );
    assert_eq!(
        data_sets[0]
            .get("next_data_offset")
            .and_then(JsonValue::as_u64),
        Some(second_offset as u64)
    );
    assert_eq!(
        data_sets[1]
            .get("data_set_offset")
            .and_then(JsonValue::as_u64),
        Some(second_offset as u64)
    );
    assert_eq!(
        data_sets[1]
            .get("acquisition")
            .and_then(|value| value.get("file_name"))
            .and_then(JsonValue::as_str),
        Some("second.fcs")
    );
}

fn unique_temp_path(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    env::temp_dir().join(format!(
        "flowjoish-cli-{prefix}-{}-{nanos}.fcs",
        std::process::id()
    ))
}

fn build_chained_test_fcs() -> (Vec<u8>, usize) {
    let mut second_offset = 0usize;
    loop {
        let first_next = second_offset.to_string();
        let first = build_test_fcs(
            vec!["FSC-A"],
            vec![vec![1.0]],
            vec![("$FIL", "first.fcs"), ("$NEXTDATA", first_next.as_str())],
        );
        let second = build_test_fcs(vec!["FSC-A"], vec![vec![2.0]], vec![("$FIL", "second.fcs")]);
        let actual_second_offset = first.len();
        if actual_second_offset == second_offset {
            let mut bytes = first;
            bytes.extend_from_slice(&second);
            return (bytes, second_offset);
        }
        second_offset = actual_second_offset;
    }
}

fn build_test_fcs(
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
