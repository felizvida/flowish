use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{self, Display, Formatter};

pub use flowjoish_core::CompensationMatrix;
use flowjoish_core::SampleFrame;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FcsHeader {
    pub version: String,
    pub text_start: usize,
    pub text_end: usize,
    pub data_start: usize,
    pub data_end: usize,
    pub analysis_start: Option<usize>,
    pub analysis_end: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FcsChannel {
    pub index: usize,
    pub short_name: String,
    pub long_name: Option<String>,
    pub bits: Option<u32>,
    pub range: Option<u64>,
    pub amplification: Option<FcsAmplification>,
    pub gain: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FcsAcquisitionMetadata {
    pub file_name: Option<String>,
    pub date: Option<String>,
    pub begin_time: Option<String>,
    pub end_time: Option<String>,
    pub cytometer: Option<String>,
    pub cytometer_serial_number: Option<String>,
    pub source: Option<String>,
    pub sample_id: Option<String>,
    pub sample_number: Option<String>,
    pub experiment: Option<String>,
    pub operator: Option<String>,
    pub plate_id: Option<String>,
    pub well_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FcsAmplification {
    pub decades: f64,
    pub zero_offset: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endianness {
    Little,
    Big,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FcsFile {
    pub data_set_offset: usize,
    pub header: FcsHeader,
    pub metadata: BTreeMap<String, String>,
    pub channels: Vec<FcsChannel>,
    pub compensation: Option<CompensationMatrix>,
    pub acquisition: FcsAcquisitionMetadata,
    pub event_count: usize,
    pub parameter_count: usize,
    pub data_type: char,
    pub byte_order: Endianness,
    pub next_data_offset: Option<usize>,
    pub events: Vec<Vec<f64>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FcsError {
    FileTooShort,
    InvalidHeader(String),
    InvalidOffset {
        field: &'static str,
        value: String,
    },
    SegmentOutOfBounds {
        segment: &'static str,
        start: usize,
        end: usize,
        len: usize,
    },
    InvalidText(String),
    InvalidMetadata(&'static str),
    Unsupported(String),
    InvalidCompensation(String),
    Utf8(String),
}

impl Display for FcsError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileTooShort => write!(f, "FCS file is shorter than the 58-byte header"),
            Self::InvalidHeader(message) => f.write_str(message),
            Self::InvalidOffset { field, value } => {
                write!(f, "invalid offset for {field}: '{value}'")
            }
            Self::SegmentOutOfBounds {
                segment,
                start,
                end,
                len,
            } => write!(
                f,
                "{} segment {}..={} is outside file length {}",
                segment, start, end, len
            ),
            Self::InvalidText(message) => f.write_str(message),
            Self::InvalidMetadata(name) => write!(f, "missing or invalid metadata field '{name}'"),
            Self::Unsupported(message) => f.write_str(message),
            Self::InvalidCompensation(message) => f.write_str(message),
            Self::Utf8(message) => f.write_str(message),
        }
    }
}

impl Error for FcsError {}

pub fn parse(bytes: &[u8]) -> Result<FcsFile, FcsError> {
    parse_data_set_at(bytes, 0)
}

pub fn parse_data_sets(bytes: &[u8]) -> Result<Vec<FcsFile>, FcsError> {
    let mut data_sets = Vec::new();
    let mut seen_offsets = BTreeSet::new();
    let mut data_set_offset = 0usize;

    loop {
        if !seen_offsets.insert(data_set_offset) {
            return Err(FcsError::InvalidHeader(format!(
                "$NEXTDATA loop detected at offset {data_set_offset}"
            )));
        }
        if data_set_offset >= bytes.len() {
            return Err(FcsError::SegmentOutOfBounds {
                segment: "DATA SET",
                start: data_set_offset,
                end: data_set_offset,
                len: bytes.len(),
            });
        }

        let parsed = parse_data_set_at(bytes, data_set_offset)?;
        let next_data_offset = parsed.next_data_offset;
        data_sets.push(parsed);

        let Some(next_data_offset) = next_data_offset else {
            break;
        };
        data_set_offset = next_data_offset;
    }

    Ok(data_sets)
}

fn parse_data_set_at(bytes: &[u8], data_set_offset: usize) -> Result<FcsFile, FcsError> {
    if bytes.len().saturating_sub(data_set_offset) < 58 {
        return Err(FcsError::FileTooShort);
    }

    let raw_header = parse_header(&bytes[data_set_offset..])?;
    let (text_start, text_end, text_origin) =
        resolve_text_offsets(bytes, data_set_offset, &raw_header)?;
    let text_segment = slice_inclusive(bytes, "TEXT", text_start, text_end)?;
    let metadata = parse_text_segment(text_segment)?;
    let event_count = required_usize(&metadata, "$TOT")?;
    let parameter_count = required_usize(&metadata, "$PAR")?;
    let data_type = required_metadata(&metadata, "$DATATYPE")?
        .chars()
        .next()
        .ok_or(FcsError::InvalidMetadata("$DATATYPE"))?;
    let byte_order = match metadata_value(&metadata, "$BYTEORD") {
        Some(value) => parse_byte_order(value)?,
        None if matches!(data_type, 'A' | 'a') => Endianness::Little,
        None => return Err(FcsError::InvalidMetadata("$BYTEORD")),
    };
    let mode = required_metadata(&metadata, "$MODE")?;
    if !mode.eq_ignore_ascii_case("L") {
        return Err(FcsError::Unsupported(format!(
            "unsupported FCS mode '{mode}', only list mode is supported"
        )));
    }
    let next_data_offset =
        resolve_next_data_offset(bytes, data_set_offset, next_data_offset(&metadata)?);

    let channels = parse_channels(&metadata, parameter_count)?;
    let compensation = parse_compensation(&metadata)?;
    let acquisition = parse_acquisition_metadata(&metadata);
    let data_length_expectation =
        data_length_expectation(&channels, event_count, parameter_count, data_type)?;
    let (data_start, data_end) = resolve_data_offsets(
        &metadata,
        &raw_header,
        bytes.len(),
        data_set_offset,
        &data_length_expectation,
    )?;
    let data_segment = slice_inclusive(bytes, "DATA", data_start, data_end)?;
    let mut events = decode_events(
        data_segment,
        &channels,
        event_count,
        parameter_count,
        data_type,
        byte_order,
    )?;
    apply_log_amplification(&mut events, &channels, data_type)?;

    Ok(FcsFile {
        data_set_offset,
        header: FcsHeader {
            text_start,
            text_end,
            data_start,
            data_end,
            analysis_start: raw_header
                .analysis_start
                .map(|offset| text_origin.apply(data_set_offset, offset)),
            analysis_end: raw_header
                .analysis_end
                .map(|offset| text_origin.apply(data_set_offset, offset)),
            ..raw_header
        },
        metadata,
        channels,
        compensation,
        acquisition,
        event_count,
        parameter_count,
        data_type,
        byte_order,
        next_data_offset,
        events,
    })
}

impl FcsFile {
    pub fn into_sample_frame(self, sample_id: impl Into<String>) -> Result<SampleFrame, FcsError> {
        let mut used = BTreeSet::new();
        let mut channels = Vec::with_capacity(self.channels.len());
        for channel in self.channels {
            let base = if channel.short_name.trim().is_empty() {
                format!("P{}", channel.index)
            } else {
                channel.short_name
            };
            let mut candidate = base.clone();
            let mut suffix = 2usize;
            while !used.insert(candidate.clone()) {
                candidate = format!("{base}#{suffix}");
                suffix += 1;
            }
            channels.push(candidate);
        }

        SampleFrame::new(sample_id, channels, self.events)
            .map_err(|error| FcsError::InvalidHeader(error.to_string()))
    }
}

fn parse_header(bytes: &[u8]) -> Result<FcsHeader, FcsError> {
    let version = std::str::from_utf8(&bytes[0..6])
        .map_err(|error| FcsError::Utf8(error.to_string()))?
        .trim()
        .to_string();
    if !version.starts_with("FCS") {
        return Err(FcsError::InvalidHeader(format!(
            "expected header to start with FCS, found '{version}'"
        )));
    }

    Ok(FcsHeader {
        version,
        text_start: parse_offset_field(bytes, 10, 18, "TEXT start")?,
        text_end: parse_offset_field(bytes, 18, 26, "TEXT end")?,
        data_start: parse_offset_field(bytes, 26, 34, "DATA start")?,
        data_end: parse_offset_field(bytes, 34, 42, "DATA end")?,
        analysis_start: parse_optional_offset_field(bytes, 42, 50, "ANALYSIS start")?,
        analysis_end: parse_optional_offset_field(bytes, 50, 58, "ANALYSIS end")?,
    })
}

fn parse_offset_field(
    bytes: &[u8],
    start: usize,
    end: usize,
    field: &'static str,
) -> Result<usize, FcsError> {
    let text = std::str::from_utf8(&bytes[start..end])
        .map_err(|error| FcsError::Utf8(error.to_string()))?
        .trim();
    if text.is_empty() {
        return Ok(0);
    }
    text.parse::<usize>().map_err(|_| FcsError::InvalidOffset {
        field,
        value: text.to_string(),
    })
}

fn parse_optional_offset_field(
    bytes: &[u8],
    start: usize,
    end: usize,
    field: &'static str,
) -> Result<Option<usize>, FcsError> {
    let value = parse_offset_field(bytes, start, end, field)?;
    if value == 0 {
        Ok(None)
    } else {
        Ok(Some(value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OffsetOrigin {
    FileAbsolute,
    DataSetRelative,
}

impl OffsetOrigin {
    fn apply(self, data_set_offset: usize, offset: usize) -> usize {
        match self {
            Self::FileAbsolute => offset,
            Self::DataSetRelative => data_set_offset.saturating_add(offset),
        }
    }
}

fn resolve_text_offsets(
    bytes: &[u8],
    data_set_offset: usize,
    header: &FcsHeader,
) -> Result<(usize, usize, OffsetOrigin), FcsError> {
    let candidates = offset_candidates(data_set_offset, header.text_start, header.text_end);
    let mut best = None;

    for (origin, start, end) in candidates {
        let score = text_candidate_score(bytes, start, end);
        if score > best.map(|(_, _, _, best_score)| best_score).unwrap_or(0) {
            best = Some((origin, start, end, score));
        }
    }

    match best {
        Some((origin, start, end, score)) if score > 0 => Ok((start, end, origin)),
        _ => Ok((
            header.text_start,
            header.text_end,
            OffsetOrigin::FileAbsolute,
        )),
    }
}

fn offset_candidates(
    data_set_offset: usize,
    start: usize,
    end: usize,
) -> Vec<(OffsetOrigin, usize, usize)> {
    if data_set_offset != 0 {
        vec![
            (
                OffsetOrigin::DataSetRelative,
                data_set_offset.saturating_add(start),
                data_set_offset.saturating_add(end),
            ),
            (OffsetOrigin::FileAbsolute, start, end),
        ]
    } else {
        vec![(OffsetOrigin::FileAbsolute, start, end)]
    }
}

fn text_candidate_score(bytes: &[u8], start: usize, end: usize) -> u8 {
    let Ok(segment) = slice_inclusive(bytes, "TEXT", start, end) else {
        return 0;
    };
    let Ok(metadata) = parse_text_segment(segment) else {
        return 0;
    };
    let has_required = metadata_value(&metadata, "$TOT").is_some()
        && metadata_value(&metadata, "$PAR").is_some()
        && metadata_value(&metadata, "$DATATYPE").is_some();
    if has_required { 3 } else { 1 }
}

fn slice_inclusive<'a>(
    bytes: &'a [u8],
    segment: &'static str,
    start: usize,
    end: usize,
) -> Result<&'a [u8], FcsError> {
    if end < start {
        return Err(FcsError::SegmentOutOfBounds {
            segment,
            start,
            end,
            len: bytes.len(),
        });
    }
    if end >= bytes.len() {
        return Err(FcsError::SegmentOutOfBounds {
            segment,
            start,
            end,
            len: bytes.len(),
        });
    }
    Ok(&bytes[start..=end])
}

fn parse_text_segment(segment: &[u8]) -> Result<BTreeMap<String, String>, FcsError> {
    if segment.is_empty() {
        return Err(FcsError::InvalidText("TEXT segment is empty".to_string()));
    }
    let delimiter = segment[0];
    let mut tokens = Vec::new();
    let mut current = Vec::new();
    let mut index = 1usize;

    while index < segment.len() {
        let byte = segment[index];
        if byte == delimiter {
            if index + 1 < segment.len() && segment[index + 1] == delimiter {
                current.push(delimiter);
                index += 2;
                continue;
            }
            let text = decode_text_token(&current);
            tokens.push(text);
            current.clear();
            index += 1;
            continue;
        }
        current.push(byte);
        index += 1;
    }

    if !current.is_empty() {
        if current
            .iter()
            .all(|byte| byte.is_ascii_whitespace() || *byte == 0)
        {
            // Some vendors pad the declared TEXT segment after the final delimiter.
        } else if is_printable_text_token(&current) && tokens.len() % 2 == 1 {
            tokens.push(decode_text_token(&current));
        } else if is_likely_metadata_key(&current) && tokens.len() % 2 == 0 {
            // A few exports end with an unterminated vendor-private key after all
            // required key/value pairs. Dropping that dangling key is safer than
            // rejecting otherwise intact event data.
        } else {
            return Err(FcsError::InvalidText(
                "TEXT segment did not terminate cleanly".to_string(),
            ));
        }
    }

    if tokens.len() % 2 != 0 {
        return Err(FcsError::InvalidText(
            "TEXT segment has an odd number of key/value tokens".to_string(),
        ));
    }

    let mut metadata = BTreeMap::new();
    for pair in tokens.chunks(2) {
        metadata.insert(pair[0].clone(), pair[1].clone());
    }
    Ok(metadata)
}

fn decode_text_token(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(value) => value.to_string(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

fn is_printable_text_token(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|byte| *byte >= 0x20 || matches!(*byte, b'\t' | b'\r' | b'\n'))
}

fn is_likely_metadata_key(bytes: &[u8]) -> bool {
    is_printable_text_token(bytes) && matches!(bytes.first(), Some(b'$' | b'&'))
}

fn canonical_metadata_key(value: &str) -> String {
    let trimmed = value.trim();
    let without_prefix = trimmed.strip_prefix('$').unwrap_or(trimmed);
    without_prefix.to_ascii_uppercase()
}

fn metadata_entry<'a>(
    metadata: &'a BTreeMap<String, String>,
    key: &str,
) -> Option<(&'a str, &'a str)> {
    if let Some((candidate, value)) = metadata.get_key_value(key) {
        return Some((candidate.as_str(), value.as_str()));
    }

    let canonical_key = canonical_metadata_key(key);
    metadata
        .iter()
        .find(|(candidate, _)| canonical_metadata_key(candidate) == canonical_key)
        .map(|(candidate, value)| (candidate.as_str(), value.as_str()))
}

fn metadata_value<'a>(metadata: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    metadata_entry(metadata, key).map(|(_, value)| value)
}

fn required_metadata<'a>(
    metadata: &'a BTreeMap<String, String>,
    key: &'static str,
) -> Result<&'a str, FcsError> {
    metadata_value(metadata, key).ok_or(FcsError::InvalidMetadata(key))
}

fn required_usize(
    metadata: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<usize, FcsError> {
    required_metadata(metadata, key)?
        .trim()
        .parse::<usize>()
        .map_err(|_| FcsError::InvalidMetadata(key))
}

fn optional_u32(metadata: &BTreeMap<String, String>, key: &str) -> Result<Option<u32>, FcsError> {
    match metadata_value(metadata, key) {
        Some(value) => value
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| FcsError::InvalidText(format!("invalid integer metadata '{key}'"))),
        None => Ok(None),
    }
}

fn optional_u64(metadata: &BTreeMap<String, String>, key: &str) -> Result<Option<u64>, FcsError> {
    match metadata_value(metadata, key) {
        Some(value) => parse_numeric_range(value)
            .map(Some)
            .map_err(|_| FcsError::InvalidText(format!("invalid numeric metadata '{key}'"))),
        None => Ok(None),
    }
}

fn parse_numeric_range(value: &str) -> Result<u64, ()> {
    let trimmed = value.trim();
    if let Ok(parsed) = trimmed.parse::<u64>() {
        return Ok(parsed);
    }

    let parsed = trimmed.parse::<f64>().map_err(|_| ())?;
    if !parsed.is_finite() || parsed < 0.0 || parsed > u64::MAX as f64 {
        return Err(());
    }
    Ok(parsed.ceil() as u64)
}

fn required_offset(
    metadata: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<usize, FcsError> {
    required_usize(metadata, key)
}

fn optional_offset(
    metadata: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<Option<usize>, FcsError> {
    match metadata_value(metadata, key) {
        Some(value) => value
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|_| FcsError::InvalidMetadata(key)),
        None => Ok(None),
    }
}

fn next_data_offset(metadata: &BTreeMap<String, String>) -> Result<Option<usize>, FcsError> {
    match optional_offset(metadata, "$NEXTDATA")? {
        Some(0) | None => Ok(None),
        Some(offset) => Ok(Some(offset)),
    }
}

fn resolve_next_data_offset(
    bytes: &[u8],
    data_set_offset: usize,
    raw_next_data_offset: Option<usize>,
) -> Option<usize> {
    let raw_next_data_offset = raw_next_data_offset?;
    if data_set_offset == 0 {
        return Some(raw_next_data_offset);
    }

    let relative_next_data_offset = data_set_offset.saturating_add(raw_next_data_offset);
    let relative_is_header = looks_like_fcs_header(bytes, relative_next_data_offset);
    let absolute_is_header = looks_like_fcs_header(bytes, raw_next_data_offset);

    if relative_is_header {
        Some(relative_next_data_offset)
    } else if absolute_is_header {
        Some(raw_next_data_offset)
    } else if relative_next_data_offset < bytes.len() {
        Some(relative_next_data_offset)
    } else {
        Some(raw_next_data_offset)
    }
}

fn looks_like_fcs_header(bytes: &[u8], offset: usize) -> bool {
    bytes
        .get(offset..offset.saturating_add(3))
        .is_some_and(|prefix| prefix == b"FCS")
}

fn resolve_data_offsets(
    metadata: &BTreeMap<String, String>,
    header: &FcsHeader,
    file_len: usize,
    data_set_offset: usize,
    data_length_expectation: &DataLengthExpectation,
) -> Result<(usize, usize), FcsError> {
    let header_candidates = if header.data_start != 0 || header.data_end != 0 {
        offset_candidates(data_set_offset, header.data_start, header.data_end)
    } else {
        Vec::new()
    };
    let metadata_candidates = match (
        optional_offset(metadata, "$BEGINDATA")?,
        optional_offset(metadata, "$ENDDATA")?,
    ) {
        (Some(start), Some(end)) => offset_candidates(data_set_offset, start, end),
        (Some(_), None) => return Err(FcsError::InvalidMetadata("$ENDDATA")),
        (None, Some(_)) => return Err(FcsError::InvalidMetadata("$BEGINDATA")),
        (None, None) => Vec::new(),
    };

    let header_candidate =
        best_data_candidate(&header_candidates, file_len, data_length_expectation);
    let metadata_candidate =
        best_data_candidate(&metadata_candidates, file_len, data_length_expectation);

    match (header_candidate, metadata_candidate) {
        (Some((header, header_score)), Some((metadata, metadata_score))) => {
            if metadata_score > header_score {
                Ok(metadata)
            } else {
                Ok(header)
            }
        }
        (Some((header, _)), None) => Ok(header),
        (None, Some((metadata, _))) => Ok(metadata),
        (None, None) => Ok((
            required_offset(metadata, "$BEGINDATA")?,
            required_offset(metadata, "$ENDDATA")?,
        )),
    }
}

fn best_data_candidate(
    candidates: &[(OffsetOrigin, usize, usize)],
    file_len: usize,
    expectation: &DataLengthExpectation,
) -> Option<((usize, usize), u8)> {
    let mut best = None;
    for (_, start, end) in candidates {
        let score = data_candidate_score((*start, *end), file_len, expectation);
        if score > best.map(|(_, best_score)| best_score).unwrap_or(0) {
            best = Some(((*start, *end), score));
        }
    }
    best
}

fn data_candidate_score(
    candidate: (usize, usize),
    file_len: usize,
    expectation: &DataLengthExpectation,
) -> u8 {
    let (start, end) = candidate;
    if end < start || end >= file_len {
        return 0;
    }
    let len = end - start + 1;
    if expectation.exact_lengths.contains(&len) {
        return 3;
    }
    if len >= expectation.minimum {
        return 2;
    }
    0
}

fn parse_channels(
    metadata: &BTreeMap<String, String>,
    parameter_count: usize,
) -> Result<Vec<FcsChannel>, FcsError> {
    (1..=parameter_count)
        .map(|index| {
            let short_name = metadata_value(metadata, &format!("$P{index}N"))
                .map(str::to_string)
                .ok_or(FcsError::InvalidMetadata("$PnN"))?;
            let long_name = metadata_value(metadata, &format!("$P{index}S")).map(str::to_string);
            let bits = optional_u32(metadata, &format!("$P{index}B"))?;
            let range = optional_u64(metadata, &format!("$P{index}R"))?;
            let amplification = optional_amplification(metadata, &format!("$P{index}E"))?;
            let gain = optional_f64(metadata, &format!("$P{index}G"))?;
            Ok(FcsChannel {
                index,
                short_name,
                long_name,
                bits,
                range,
                amplification,
                gain,
            })
        })
        .collect()
}

fn optional_amplification(
    metadata: &BTreeMap<String, String>,
    key: &str,
) -> Result<Option<FcsAmplification>, FcsError> {
    let Some(value) = metadata_value(metadata, key) else {
        return Ok(None);
    };
    let tokens = value.split(',').map(str::trim).collect::<Vec<_>>();
    if tokens.len() != 2 || tokens.iter().any(|token| token.is_empty()) {
        return Err(FcsError::InvalidText(format!(
            "invalid amplification metadata '{key}'"
        )));
    }

    let decades = parse_finite_f64(tokens[0], key)?;
    let zero_offset = parse_finite_f64(tokens[1], key)?;
    if decades < 0.0 || zero_offset < 0.0 {
        return Err(FcsError::InvalidText(format!(
            "invalid negative amplification metadata '{key}'"
        )));
    }

    Ok(Some(FcsAmplification {
        decades,
        zero_offset,
    }))
}

impl FcsChannel {
    /// Whether stored values for this channel are log-amplified channel
    /// numbers that the parser converts to linear scale values.
    ///
    /// Per FCS 3.1, `$PnE` with `f1 > 0` applies to integer data only; for
    /// floating-point data the values are already on a linear scale and a
    /// non-zero `$PnE` is ignored (as flowCore and FlowKit do).
    pub fn uses_log_amplification(&self, data_type: char) -> bool {
        matches!(data_type, 'I' | 'i')
            && self
                .amplification
                .is_some_and(|amplification| amplification.decades > 0.0)
    }
}

/// Convert log-amplified integer channel numbers to linear scale values:
/// `value = 10^(f1 · channel / $PnR) · f2`, with `f2 = 0` treated as `1`.
///
/// This matches flowCore's default `read.FCS(transformation = "linearize")`
/// and FlowKit. `$PnG` is reported in metadata but intentionally not applied,
/// matching flowCore's default and FlowJo's displayed values.
fn apply_log_amplification(
    events: &mut [Vec<f64>],
    channels: &[FcsChannel],
    data_type: char,
) -> Result<(), FcsError> {
    let mut log_channels = Vec::new();
    for (position, channel) in channels.iter().enumerate() {
        if !channel.uses_log_amplification(data_type) {
            continue;
        }
        let Some(amplification) = channel.amplification else {
            continue;
        };
        let range = match channel.range {
            Some(range) if range > 0 => range as f64,
            _ => {
                return Err(FcsError::InvalidText(format!(
                    "log-amplified parameter $P{}E requires a positive $P{}R",
                    channel.index, channel.index
                )));
            }
        };
        let zero_offset = if amplification.zero_offset > 0.0 {
            amplification.zero_offset
        } else {
            1.0
        };
        log_channels.push((position, amplification.decades, range, zero_offset));
    }

    if log_channels.is_empty() {
        return Ok(());
    }

    for row in events.iter_mut() {
        for &(position, decades, range, zero_offset) in &log_channels {
            if let Some(value) = row.get_mut(position) {
                *value = 10f64.powf(decades * *value / range) * zero_offset;
            }
        }
    }
    Ok(())
}

fn optional_f64(metadata: &BTreeMap<String, String>, key: &str) -> Result<Option<f64>, FcsError> {
    match metadata_value(metadata, key) {
        Some(value) => parse_finite_f64(value.trim(), key).map(Some),
        None => Ok(None),
    }
}

fn parse_finite_f64(value: &str, key: &str) -> Result<f64, FcsError> {
    let parsed = value
        .parse::<f64>()
        .map_err(|_| FcsError::InvalidText(format!("invalid numeric metadata '{key}'")))?;
    if !parsed.is_finite() {
        return Err(FcsError::InvalidText(format!(
            "non-finite numeric metadata '{key}'"
        )));
    }
    Ok(parsed)
}

fn parse_acquisition_metadata(metadata: &BTreeMap<String, String>) -> FcsAcquisitionMetadata {
    FcsAcquisitionMetadata {
        file_name: optional_text(metadata, &["$FIL", "FIL"]),
        date: optional_text(metadata, &["$DATE", "DATE"]),
        begin_time: optional_text(metadata, &["$BTIM", "BTIM"]),
        end_time: optional_text(metadata, &["$ETIM", "ETIM"]),
        cytometer: optional_text(metadata, &["$CYT", "CYT"]),
        cytometer_serial_number: optional_text(metadata, &["$CYTSN", "CYTSN"]),
        source: optional_text(metadata, &["$SRC", "SRC"]),
        sample_id: optional_text(metadata, &["$SAMPLEID", "SAMPLEID", "$SMID", "SMID"]),
        sample_number: optional_text(metadata, &["$SMNO", "SMNO"]),
        experiment: optional_text(metadata, &["$EXP", "EXP"]),
        operator: optional_text(metadata, &["$OP", "OP"]),
        plate_id: optional_text(metadata, &["$PLATEID", "PLATEID"]),
        well_id: optional_text(metadata, &["$WELLID", "WELLID"]),
    }
}

fn optional_text(metadata: &BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        metadata_value(metadata, key)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

fn parse_compensation(
    metadata: &BTreeMap<String, String>,
) -> Result<Option<CompensationMatrix>, FcsError> {
    let entry = ["$SPILLOVER", "SPILLOVER", "$SPILL", "SPILL"]
        .iter()
        .find_map(|key| {
            metadata_entry(metadata, key)
                .map(|(source, value)| (source.to_string(), value.to_string()))
        });

    let Some((source_key, raw)) = entry else {
        return Ok(None);
    };

    let tokens = raw
        .split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    if tokens.is_empty() {
        return Err(FcsError::InvalidCompensation(
            "compensation entry is empty".to_string(),
        ));
    }

    let dimension = tokens[0]
        .parse::<usize>()
        .map_err(|_| FcsError::InvalidCompensation("invalid spillover dimension".to_string()))?;
    let expected = 1 + dimension + dimension * dimension;
    if tokens.len() == 1 + dimension {
        return Ok(None);
    }
    if tokens.len() != expected {
        return Err(FcsError::InvalidCompensation(format!(
            "spillover entry expected {expected} tokens but found {}",
            tokens.len()
        )));
    }

    let parameter_names = tokens[1..1 + dimension]
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    let values = tokens[1 + dimension..]
        .iter()
        .map(|value| {
            let parsed = value.parse::<f64>().map_err(|_| {
                FcsError::InvalidCompensation("spillover matrix contains invalid float".to_string())
            })?;
            if !parsed.is_finite() {
                return Err(FcsError::InvalidCompensation(
                    "spillover matrix contains non-finite value".to_string(),
                ));
            }
            Ok(parsed)
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Some(CompensationMatrix {
        source_key,
        dimension,
        parameter_names,
        values,
    }))
}

fn parse_byte_order(value: &str) -> Result<Endianness, FcsError> {
    let normalized = value.replace(' ', "");
    match normalized.as_str() {
        "1,2,3,4" | "1,2" => Ok(Endianness::Little),
        "4,3,2,1" | "2,1" => Ok(Endianness::Big),
        _ => Err(FcsError::Unsupported(format!(
            "unsupported byte order '{value}'"
        ))),
    }
}

fn decode_events(
    bytes: &[u8],
    channels: &[FcsChannel],
    event_count: usize,
    parameter_count: usize,
    data_type: char,
    byte_order: Endianness,
) -> Result<Vec<Vec<f64>>, FcsError> {
    let event_layout = match data_type {
        'I' | 'i' => {
            let bit_widths = channels
                .iter()
                .map(|channel| {
                    let bits = channel.bits.ok_or(FcsError::InvalidMetadata("$PnB"))?;
                    if bits == 0 || bits > 64 {
                        return Err(FcsError::Unsupported(format!(
                            "unsupported integer width {} bits",
                            bits
                        )));
                    }
                    Ok(bits)
                })
                .collect::<Result<Vec<_>, _>>()?;
            if bit_widths.iter().all(|bits| bits % 8 == 0) {
                EventLayout::ByteAligned(
                    bit_widths.iter().map(|bits| (*bits / 8) as usize).collect(),
                )
            } else {
                let bits_per_event = bit_widths
                    .iter()
                    .try_fold(0usize, |total, bits| total.checked_add(*bits as usize))
                    .ok_or_else(|| {
                        FcsError::Unsupported("integer event width overflow".to_string())
                    })?;
                EventLayout::BitPacked {
                    bit_widths,
                    bits_per_event,
                    storage: infer_packed_integer_storage(
                        bytes.len(),
                        bits_per_event,
                        event_count,
                    )?,
                }
            }
        }
        'F' | 'f' => EventLayout::ByteAligned(vec![4; parameter_count]),
        'D' | 'd' => EventLayout::ByteAligned(vec![8; parameter_count]),
        'A' | 'a' => EventLayout::ByteAligned(channel_byte_widths(channels, "ASCII")?),
        other => {
            return Err(FcsError::Unsupported(format!(
                "unsupported data type '{other}'"
            )));
        }
    };

    match event_layout {
        EventLayout::ByteAligned(bytes_per_event) => decode_byte_aligned_events(
            bytes,
            bytes_per_event,
            event_count,
            parameter_count,
            data_type,
            byte_order,
        ),
        EventLayout::BitPacked {
            bit_widths,
            bits_per_event,
            storage,
        } => decode_bit_packed_integer_events(
            bytes,
            &bit_widths,
            bits_per_event,
            event_count,
            storage,
            byte_order,
        ),
    }
}

struct DataLengthExpectation {
    minimum: usize,
    exact_lengths: Vec<usize>,
}

fn data_length_expectation(
    channels: &[FcsChannel],
    event_count: usize,
    parameter_count: usize,
    data_type: char,
) -> Result<DataLengthExpectation, FcsError> {
    let bytes_per_event_candidates = match data_type {
        'I' | 'i' => {
            let bit_widths = channels
                .iter()
                .map(|channel| {
                    let bits = channel.bits.ok_or(FcsError::InvalidMetadata("$PnB"))?;
                    if bits == 0 || bits > 64 {
                        return Err(FcsError::Unsupported(format!(
                            "unsupported integer width {} bits",
                            bits
                        )));
                    }
                    Ok(bits)
                })
                .collect::<Result<Vec<_>, _>>()?;
            if bit_widths.iter().all(|bits| bits % 8 == 0) {
                vec![
                    bit_widths
                        .iter()
                        .try_fold(0usize, |total, bits| {
                            total.checked_add((*bits / 8) as usize)
                        })
                        .ok_or_else(|| {
                            FcsError::Unsupported("integer event width overflow".to_string())
                        })?,
                ]
            } else {
                let bits_per_event = bit_widths
                    .iter()
                    .try_fold(0usize, |total, bits| total.checked_add(*bits as usize))
                    .ok_or_else(|| {
                        FcsError::Unsupported("integer event width overflow".to_string())
                    })?;
                let global_bytes =
                    bits_to_bytes(bits_per_event.checked_mul(event_count).ok_or_else(|| {
                        FcsError::Unsupported("integer DATA bit width overflow".to_string())
                    })?);
                let padded_bytes = bits_to_bytes(bits_per_event)
                    .checked_mul(event_count)
                    .ok_or_else(|| {
                        FcsError::Unsupported("integer DATA byte width overflow".to_string())
                    })?;
                let mut exact_lengths = vec![global_bytes, padded_bytes];
                exact_lengths.sort_unstable();
                exact_lengths.dedup();
                return Ok(DataLengthExpectation {
                    minimum: *exact_lengths.first().unwrap_or(&0),
                    exact_lengths,
                });
            }
        }
        'F' | 'f' => vec![parameter_count.checked_mul(4).ok_or_else(|| {
            FcsError::Unsupported("floating-point event width overflow".to_string())
        })?],
        'D' | 'd' => vec![
            parameter_count
                .checked_mul(8)
                .ok_or_else(|| FcsError::Unsupported("double event width overflow".to_string()))?,
        ],
        'A' | 'a' => vec![
            channel_byte_widths(channels, "ASCII")?
                .iter()
                .try_fold(0usize, |total, width| total.checked_add(*width))
                .ok_or_else(|| FcsError::Unsupported("ASCII event width overflow".to_string()))?,
        ],
        other => {
            return Err(FcsError::Unsupported(format!(
                "unsupported data type '{other}'"
            )));
        }
    };

    let exact_lengths = bytes_per_event_candidates
        .into_iter()
        .map(|bytes_per_event| {
            bytes_per_event
                .checked_mul(event_count)
                .ok_or_else(|| FcsError::Unsupported("DATA byte width overflow".to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let minimum = *exact_lengths.iter().min().unwrap_or(&0);
    Ok(DataLengthExpectation {
        minimum,
        exact_lengths,
    })
}

fn channel_byte_widths(channels: &[FcsChannel], label: &str) -> Result<Vec<usize>, FcsError> {
    channels
        .iter()
        .map(|channel| {
            let bits = channel.bits.ok_or(FcsError::InvalidMetadata("$PnB"))?;
            if bits == 0 || bits % 8 != 0 {
                return Err(FcsError::Unsupported(format!(
                    "unsupported {label} width {} bits",
                    bits
                )));
            }
            Ok((bits / 8) as usize)
        })
        .collect()
}

enum EventLayout {
    ByteAligned(Vec<usize>),
    BitPacked {
        bit_widths: Vec<u32>,
        bits_per_event: usize,
        storage: PackedIntegerStorage,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackedIntegerStorage {
    GlobalBitStream,
    EventBytePadded,
}

fn infer_packed_integer_storage(
    available_bytes: usize,
    bits_per_event: usize,
    event_count: usize,
) -> Result<PackedIntegerStorage, FcsError> {
    let global_expected = bits_to_bytes(
        bits_per_event
            .checked_mul(event_count)
            .ok_or_else(|| FcsError::Unsupported("integer DATA bit width overflow".to_string()))?,
    );
    let padded_expected = bits_to_bytes(bits_per_event)
        .checked_mul(event_count)
        .ok_or_else(|| FcsError::Unsupported("integer DATA byte width overflow".to_string()))?;

    // Prefer exact global bit-stream matches; otherwise accept record layouts
    // where each event is padded to the next byte boundary.
    if available_bytes == global_expected {
        return Ok(PackedIntegerStorage::GlobalBitStream);
    }
    if available_bytes >= padded_expected {
        return Ok(PackedIntegerStorage::EventBytePadded);
    }
    if available_bytes >= global_expected {
        return Ok(PackedIntegerStorage::GlobalBitStream);
    }

    Err(FcsError::InvalidHeader(format!(
        "DATA segment is {} bytes but at least {} were required",
        available_bytes,
        global_expected.min(padded_expected)
    )))
}

fn bits_to_bytes(bits: usize) -> usize {
    bits.div_ceil(8)
}

fn decode_byte_aligned_events(
    bytes: &[u8],
    bytes_per_event: Vec<usize>,
    event_count: usize,
    parameter_count: usize,
    data_type: char,
    byte_order: Endianness,
) -> Result<Vec<Vec<f64>>, FcsError> {
    let expected_bytes = bytes_per_event.iter().sum::<usize>() * event_count;
    if bytes.len() < expected_bytes {
        return Err(FcsError::InvalidHeader(format!(
            "DATA segment is {} bytes but at least {} were required",
            bytes.len(),
            expected_bytes
        )));
    }

    let mut cursor = 0usize;
    let mut events = Vec::with_capacity(event_count);
    for _event_index in 0..event_count {
        let mut row = Vec::with_capacity(parameter_count);
        for width in &bytes_per_event {
            let end = cursor + *width;
            let cell = &bytes[cursor..end];
            let value = match data_type {
                'I' | 'i' => read_integer(cell, byte_order) as f64,
                'F' | 'f' => read_f32(cell, byte_order)? as f64,
                'D' | 'd' => read_f64(cell, byte_order)?,
                'A' | 'a' => read_ascii_number(cell)?,
                _ => unreachable!(),
            };
            row.push(value);
            cursor = end;
        }
        events.push(row);
    }
    Ok(events)
}

fn decode_bit_packed_integer_events(
    bytes: &[u8],
    bit_widths: &[u32],
    bits_per_event: usize,
    event_count: usize,
    storage: PackedIntegerStorage,
    byte_order: Endianness,
) -> Result<Vec<Vec<f64>>, FcsError> {
    let required_bytes = match storage {
        PackedIntegerStorage::GlobalBitStream => {
            bits_to_bytes(bits_per_event.checked_mul(event_count).ok_or_else(|| {
                FcsError::Unsupported("integer DATA bit width overflow".to_string())
            })?)
        }
        PackedIntegerStorage::EventBytePadded => bits_to_bytes(bits_per_event)
            .checked_mul(event_count)
            .ok_or_else(|| FcsError::Unsupported("integer DATA byte width overflow".to_string()))?,
    };
    if bytes.len() < required_bytes {
        return Err(FcsError::InvalidHeader(format!(
            "DATA segment is {} bytes but at least {} were required",
            bytes.len(),
            required_bytes
        )));
    }

    let mut events = Vec::with_capacity(event_count);
    let event_stride_bits = match storage {
        PackedIntegerStorage::GlobalBitStream => bits_per_event,
        PackedIntegerStorage::EventBytePadded => bits_to_bytes(bits_per_event) * 8,
    };
    for event_index in 0..event_count {
        let mut bit_cursor = event_index * event_stride_bits;
        let mut row = Vec::with_capacity(bit_widths.len());
        for width in bit_widths {
            row.push(read_packed_integer(bytes, bit_cursor, *width, byte_order)? as f64);
            bit_cursor += *width as usize;
        }
        events.push(row);
    }
    Ok(events)
}

fn read_integer(bytes: &[u8], endianness: Endianness) -> u64 {
    match endianness {
        Endianness::Little => bytes.iter().enumerate().fold(0u64, |acc, (index, byte)| {
            acc | (u64::from(*byte) << (index * 8))
        }),
        Endianness::Big => bytes
            .iter()
            .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte)),
    }
}

fn read_packed_integer(
    bytes: &[u8],
    start_bit: usize,
    width: u32,
    endianness: Endianness,
) -> Result<u64, FcsError> {
    if width == 0 || width > 64 {
        return Err(FcsError::Unsupported(format!(
            "unsupported integer width {} bits",
            width
        )));
    }

    let mut value = 0u64;
    for bit_index in 0..width as usize {
        let bit = read_packed_bit(bytes, start_bit + bit_index, endianness)?;
        match endianness {
            Endianness::Little => value |= u64::from(bit) << bit_index,
            Endianness::Big => value = (value << 1) | u64::from(bit),
        }
    }
    Ok(value)
}

fn read_packed_bit(bytes: &[u8], bit_index: usize, endianness: Endianness) -> Result<u8, FcsError> {
    let byte = bytes
        .get(bit_index / 8)
        .ok_or_else(|| FcsError::InvalidHeader("packed integer DATA ended early".to_string()))?;
    let bit_in_byte = bit_index % 8;
    let shift = match endianness {
        Endianness::Little => bit_in_byte,
        Endianness::Big => 7 - bit_in_byte,
    };
    Ok((byte >> shift) & 1)
}

fn read_ascii_number(bytes: &[u8]) -> Result<f64, FcsError> {
    let text = std::str::from_utf8(bytes).map_err(|error| FcsError::Utf8(error.to_string()))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(FcsError::InvalidText(
            "ASCII event value is empty".to_string(),
        ));
    }
    trimmed
        .parse::<f64>()
        .map_err(|_| FcsError::InvalidText(format!("invalid ASCII event value '{trimmed}'")))
}

fn read_f32(bytes: &[u8], endianness: Endianness) -> Result<f32, FcsError> {
    if bytes.len() != 4 {
        return Err(FcsError::Unsupported(format!(
            "expected 4 bytes for f32, found {}",
            bytes.len()
        )));
    }
    let mut buffer = [0u8; 4];
    buffer.copy_from_slice(bytes);
    Ok(match endianness {
        Endianness::Little => f32::from_le_bytes(buffer),
        Endianness::Big => f32::from_be_bytes(buffer),
    })
}

fn read_f64(bytes: &[u8], endianness: Endianness) -> Result<f64, FcsError> {
    if bytes.len() != 8 {
        return Err(FcsError::Unsupported(format!(
            "expected 8 bytes for f64, found {}",
            bytes.len()
        )));
    }
    let mut buffer = [0u8; 8];
    buffer.copy_from_slice(bytes);
    Ok(match endianness {
        Endianness::Little => f64::from_le_bytes(buffer),
        Endianness::Big => f64::from_be_bytes(buffer),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CompensationMatrix, Endianness, FcsAmplification, FcsError, parse, parse_data_sets,
    };

    #[test]
    fn parses_channels_metadata_and_compensation() {
        let bytes = build_test_fcs(
            vec!["FSC-A", "SSC-A"],
            vec![vec![1.0, 2.0], vec![3.0, 4.0]],
            Some(("SPILLOVER", "2,FSC-A,SSC-A,1,0.1,0.2,1")),
        );

        let parsed = parse(&bytes).expect("valid fcs");
        assert_eq!(parsed.event_count, 2);
        assert_eq!(parsed.parameter_count, 2);
        assert_eq!(parsed.byte_order, Endianness::Little);
        assert_eq!(parsed.channels[0].short_name, "FSC-A");
        assert_eq!(
            parsed.compensation,
            Some(CompensationMatrix {
                source_key: "SPILLOVER".to_string(),
                dimension: 2,
                parameter_names: vec!["FSC-A".to_string(), "SSC-A".to_string()],
                values: vec![1.0, 0.1, 0.2, 1.0],
            })
        );
        assert_eq!(parsed.events, vec![vec![1.0, 2.0], vec![3.0, 4.0]]);
    }

    #[test]
    fn ignores_incomplete_spillover_entries_without_matrix_values() {
        let bytes = build_test_fcs(
            vec!["FITC-A", "PE-A"],
            vec![vec![1.0, 2.0]],
            Some(("$SPILLOVER", "2,FITC-A,PE-A")),
        );

        let parsed = parse(&bytes).expect("incomplete spillover metadata should not block events");
        assert_eq!(parsed.compensation, None);
        assert_eq!(parsed.events, vec![vec![1.0, 2.0]]);
    }

    #[test]
    fn rejects_non_finite_spillover_values() {
        let bytes = build_test_fcs(
            vec!["FITC-A", "PE-A"],
            vec![vec![1.0, 2.0]],
            Some(("$SPILLOVER", "2,FITC-A,PE-A,1,NaN,0,1")),
        );

        let error = parse(&bytes).expect_err("non-finite spillover matrix");
        assert!(matches!(
            error,
            FcsError::InvalidCompensation(message) if message.contains("non-finite")
        ));
    }

    #[test]
    fn parses_acquisition_metadata_with_tolerant_keywords() {
        let bytes = build_test_fcs_with_extra_metadata(
            vec!["FSC-A"],
            vec![vec![1.0]],
            vec![
                ("$FIL", " specimen-a.fcs "),
                ("date", "2026-03-20"),
                ("BTIM", "10:11:12"),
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
        );

        let parsed = parse(&bytes).expect("acquisition metadata fcs");
        assert_eq!(
            parsed.acquisition.file_name.as_deref(),
            Some("specimen-a.fcs")
        );
        assert_eq!(parsed.acquisition.date.as_deref(), Some("2026-03-20"));
        assert_eq!(parsed.acquisition.begin_time.as_deref(), Some("10:11:12"));
        assert_eq!(parsed.acquisition.end_time.as_deref(), Some("10:22:33"));
        assert_eq!(
            parsed.acquisition.cytometer.as_deref(),
            Some("BD LSRFortessa")
        );
        assert_eq!(
            parsed.acquisition.cytometer_serial_number.as_deref(),
            Some("SN-42")
        );
        assert_eq!(parsed.acquisition.source.as_deref(), Some("PBMC"));
        assert_eq!(parsed.acquisition.sample_id.as_deref(), Some("donor-7"));
        assert_eq!(parsed.acquisition.sample_number.as_deref(), Some("A001"));
        assert_eq!(
            parsed.acquisition.experiment.as_deref(),
            Some("activation-panel")
        );
        assert_eq!(parsed.acquisition.operator.as_deref(), Some("Dr. Example"));
        assert_eq!(parsed.acquisition.plate_id.as_deref(), Some("Plate-1"));
        assert_eq!(parsed.acquisition.well_id.as_deref(), Some("B07"));
    }

    #[test]
    fn converts_to_core_sample_frame() {
        let bytes = build_test_fcs(vec!["CD3", "CD3"], vec![vec![5.0, 6.0]], None);
        let parsed = parse(&bytes).expect("valid fcs");
        let sample = parsed.into_sample_frame("sample-a").expect("sample frame");
        assert_eq!(sample.channels(), &["CD3".to_string(), "CD3#2".to_string()]);
    }

    #[test]
    fn parses_channel_amplification_and_gain_metadata() {
        let bytes = build_test_fcs_with_extra_metadata(
            vec!["FL1-A"],
            vec![vec![1.0]],
            vec![("$P1E", "4.5,1"), ("$P1G", "2.25")],
        );

        let parsed = parse(&bytes).expect("channel scale metadata fcs");
        assert_eq!(
            parsed.channels[0].amplification,
            Some(FcsAmplification {
                decades: 4.5,
                zero_offset: 1.0
            })
        );
        assert_eq!(parsed.channels[0].gain, Some(2.25));
        // Floating-point data is already linear; $PnE must not be re-applied
        // and $PnG is reported but not applied.
        assert!(!parsed.channels[0].uses_log_amplification(parsed.data_type));
        assert_eq!(parsed.events, vec![vec![1.0]]);
    }

    #[test]
    fn decodes_log_amplified_integer_channels_to_linear_values() {
        let bytes = build_integer_test_fcs_with_extra_metadata(
            vec![
                ("FL1-H", 16, 1024),
                ("FL2-H", 16, 1024),
                ("FSC-H", 16, 1024),
            ],
            vec![
                vec![0, 0, 0],
                vec![256, 256, 256],
                vec![512, 512, 512],
                vec![1023, 1023, 1023],
            ],
            Endianness::Little,
            PackedTestStorage::EventBytePadded,
            vec![
                // CellQuest-style "4,0": zero offset of 0 is treated as 1.
                ("$P1E", "4,0"),
                ("$P2E", "2,2"),
                ("$P3E", "0,0"),
                ("$P3G", "2.5"),
            ],
        );

        let parsed = parse(&bytes).expect("log-amplified integer FCS");
        assert!(parsed.channels[0].uses_log_amplification(parsed.data_type));
        assert!(parsed.channels[1].uses_log_amplification(parsed.data_type));
        assert!(!parsed.channels[2].uses_log_amplification(parsed.data_type));

        // value = 10^(f1 * channel / $PnR) * f2, reference values from Python.
        let expected = [
            [1.0, 2.0, 0.0],
            [10.0, 6.324555320336759, 256.0],
            [100.0, 20.0, 512.0],
            [9910.45856248861, 199.10257218317003, 1023.0],
        ];
        for (row, expected_row) in parsed.events.iter().zip(expected.iter()) {
            for (actual, expected) in row.iter().zip(expected_row.iter()) {
                assert!(
                    (actual - expected).abs() <= 1e-9 * expected.abs().max(1.0),
                    "expected {expected}, got {actual}"
                );
            }
        }
    }

    #[test]
    fn rejects_log_amplified_integer_channels_without_range() {
        let bytes = build_integer_test_fcs_with_extra_metadata(
            vec![("FL1-H", 16, 0)],
            vec![vec![512]],
            Endianness::Little,
            PackedTestStorage::EventBytePadded,
            vec![("$P1E", "4,1")],
        );

        let error = parse(&bytes).expect_err("log channel without range should fail");
        assert_eq!(
            error,
            FcsError::InvalidText(
                "log-amplified parameter $P1E requires a positive $P1R".to_string()
            )
        );
    }

    #[test]
    fn reports_multiple_data_set_offset_without_blocking_first_data_set() {
        let mut bytes = build_test_fcs(vec!["FSC-A"], vec![vec![1.0]], None);
        replace_all_ascii(&mut bytes, "/$NEXTDATA/0/", "/$NEXTDATA/1/");

        let parsed = parse(&bytes).expect("first data set remains parseable");
        assert_eq!(parsed.next_data_offset, Some(1));
        assert_eq!(parsed.events, vec![vec![1.0]]);
    }

    #[test]
    fn parses_chained_data_sets_from_nextdata() {
        let (bytes, second_offset) = build_chained_test_fcs(false);

        let parsed = parse_data_sets(&bytes).expect("chained FCS data sets");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].data_set_offset, 0);
        assert_eq!(parsed[0].next_data_offset, Some(second_offset));
        assert_eq!(
            parsed[0].acquisition.file_name.as_deref(),
            Some("first.fcs")
        );
        assert_eq!(parsed[0].events, vec![vec![1.0]]);
        assert_eq!(parsed[1].data_set_offset, second_offset);
        assert_eq!(parsed[1].next_data_offset, None);
        assert_eq!(
            parsed[1].acquisition.file_name.as_deref(),
            Some("second.fcs")
        );
        assert_eq!(parsed[1].header.text_start, second_offset + 58);
        assert_eq!(parsed[1].events, vec![vec![2.0]]);
    }

    #[test]
    fn rejects_nextdata_loops() {
        let (bytes, second_offset) = build_chained_test_fcs(true);

        let error = parse_data_sets(&bytes).expect_err("looping NEXTDATA chain");
        assert!(matches!(
            error,
            FcsError::InvalidHeader(message)
                if message.contains("$NEXTDATA loop") && message.contains(&second_offset.to_string())
        ));
    }

    #[test]
    fn resolves_relative_nextdata_offsets_after_first_data_set() {
        let (bytes, second_offset, third_offset) = build_three_data_set_fcs_with_relative_second();

        let parsed = parse_data_sets(&bytes).expect("three chained FCS data sets");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].next_data_offset, Some(second_offset));
        assert_eq!(parsed[1].data_set_offset, second_offset);
        assert_eq!(parsed[1].next_data_offset, Some(third_offset));
        assert_eq!(parsed[2].data_set_offset, third_offset);
        assert_eq!(
            parsed[2].acquisition.file_name.as_deref(),
            Some("third.fcs")
        );
        assert_eq!(parsed[2].events, vec![vec![3.0]]);
    }

    #[test]
    fn falls_back_to_text_data_offsets_when_header_offsets_are_out_of_bounds() {
        let mut bytes = build_test_fcs(vec!["FSC-A"], vec![vec![1.0]], None);
        let original = parse(&bytes).expect("baseline fcs");
        bytes[26..34].copy_from_slice(format!("{:>8}", 9_999_999).as_bytes());
        bytes[34..42].copy_from_slice(format!("{:>8}", 9_999_999).as_bytes());

        let parsed = parse(&bytes).expect("TEXT data offsets should recover stale header offsets");
        assert_eq!(parsed.header.data_start, original.header.data_start);
        assert_eq!(parsed.header.data_end, original.header.data_end);
        assert_eq!(parsed.events, vec![vec![1.0]]);
    }

    #[test]
    fn falls_back_to_text_data_offsets_when_header_segment_is_too_short() {
        let mut bytes = build_test_fcs(vec!["FSC-A", "SSC-A"], vec![vec![1.0, 2.0]], None);
        let original = parse(&bytes).expect("baseline fcs");
        write_field(&mut bytes, 26, 34, original.header.data_start);
        write_field(&mut bytes, 34, 42, original.header.data_start + 3);

        let parsed = parse(&bytes).expect("TEXT data offsets should recover short header segment");
        assert_eq!(parsed.header.data_start, original.header.data_start);
        assert_eq!(parsed.header.data_end, original.header.data_end);
        assert_eq!(parsed.events, vec![vec![1.0, 2.0]]);
    }

    #[test]
    fn prefers_exact_text_data_offsets_over_oversized_header_segment() {
        let mut bytes = build_test_fcs(vec!["FSC-A"], vec![vec![1.0]], None);
        let original = parse(&bytes).expect("baseline fcs");
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        write_field(&mut bytes, 26, 34, original.header.data_start);
        write_field(&mut bytes, 34, 42, original.header.data_end + 4);

        let parsed = parse(&bytes).expect("exact TEXT offsets should beat oversized header span");
        assert_eq!(parsed.header.data_start, original.header.data_start);
        assert_eq!(parsed.header.data_end, original.header.data_end);
        assert_eq!(parsed.events, vec![vec![1.0]]);
    }

    #[test]
    fn parses_text_segments_with_trailing_padding() {
        let metadata = super::parse_text_segment(b"/$TOT/1/$PAR/2/        ")
            .expect("trailing padding after the final delimiter is recoverable");

        assert_eq!(metadata.get("$TOT"), Some(&"1".to_string()));
        assert_eq!(metadata.get("$PAR"), Some(&"2".to_string()));
    }

    #[test]
    fn parses_text_segments_with_unclosed_final_values() {
        let metadata = super::parse_text_segment(b"/$TOT/1/$SRC/final value")
            .expect("a printable final value can be recovered without a closing delimiter");

        assert_eq!(metadata.get("$SRC"), Some(&"final value".to_string()));
    }

    #[test]
    fn ignores_trailing_dangling_private_metadata_keys() {
        let metadata = super::parse_text_segment(b"/$TOT/1/&13Analysis Doc.\\")
            .expect("dangling vendor-private keys after complete pairs are recoverable");

        assert_eq!(metadata.get("$TOT"), Some(&"1".to_string()));
        assert_eq!(metadata.get("&13Analysis Doc.\\"), None);
    }

    #[test]
    fn decodes_non_utf8_text_tokens_as_latin1() {
        let metadata = super::parse_text_segment(b"/$SRC/caf\xe9/")
            .expect("vendor Latin-1 metadata is recoverable");

        assert_eq!(metadata.get("$SRC"), Some(&"café".to_string()));
    }

    #[test]
    fn parses_decimal_channel_ranges_lossily_for_summary_metadata() {
        assert_eq!(super::parse_numeric_range("23.4094"), Ok(24));
    }

    #[test]
    fn parses_event_byte_padded_non_byte_aligned_integer_payloads() {
        let bytes = build_integer_test_fcs(
            vec![("FL1-A", 10, 1024), ("FL2-A", 10, 1024)],
            vec![vec![0x155, 0x2aa], vec![0x3ff, 0x001]],
            Endianness::Little,
            PackedTestStorage::EventBytePadded,
        );

        let parsed = parse(&bytes).expect("byte-padded packed integer FCS");
        assert_eq!(
            parsed.events,
            vec![
                vec![0x155 as f64, 0x2aa as f64],
                vec![0x3ff as f64, 0x001 as f64]
            ]
        );
    }

    #[test]
    fn parses_global_bit_stream_non_byte_aligned_integer_payloads() {
        let bytes = build_integer_test_fcs(
            vec![("FL1-A", 10, 1024), ("FL2-A", 10, 1024)],
            vec![vec![0x155, 0x2aa], vec![0x3ff, 0x001]],
            Endianness::Big,
            PackedTestStorage::GlobalBitStream,
        );

        let parsed = parse(&bytes).expect("globally packed integer FCS");
        assert_eq!(
            parsed.events,
            vec![
                vec![0x155 as f64, 0x2aa as f64],
                vec![0x3ff as f64, 0x001 as f64]
            ]
        );
    }

    #[test]
    fn parses_fixed_width_ascii_event_payloads() {
        let bytes = build_ascii_test_fcs(
            vec![("FSC-A", 12, 100_000), ("SSC-A", 12, 100_000)],
            vec![vec![12.5, -3.0], vec![1000.0, 0.0125]],
            true,
        );

        let parsed = parse(&bytes).expect("fixed-width ASCII FCS");
        assert_eq!(parsed.data_type, 'A');
        assert_eq!(parsed.events, vec![vec![12.5, -3.0], vec![1000.0, 0.0125]]);
    }

    #[test]
    fn parses_ascii_payloads_without_byte_order_metadata() {
        let bytes = build_ascii_test_fcs(
            vec![("FL1-A", 10, 100_000), ("FL2-A", 10, 100_000)],
            vec![vec![1.0, 2.5]],
            false,
        );

        let parsed = parse(&bytes).expect("ASCII FCS without byte order");
        assert_eq!(parsed.byte_order, Endianness::Little);
        assert_eq!(parsed.events, vec![vec![1.0, 2.5]]);
    }

    #[test]
    fn parses_lowercase_standard_metadata_keywords() {
        let mut bytes = build_test_fcs(
            vec!["FSC-A"],
            vec![vec![42.0]],
            Some(("spillover", "1,FSC-A,1")),
        );
        replace_all_ascii(&mut bytes, "$TOT", "$tot");
        replace_all_ascii(&mut bytes, "$PAR", "$par");
        replace_all_ascii(&mut bytes, "$DATATYPE", "$datatype");
        replace_all_ascii(&mut bytes, "$BYTEORD", "$byteord");
        replace_all_ascii(&mut bytes, "$MODE", "$mode");
        replace_all_ascii(&mut bytes, "$BEGINDATA", "$begindata");
        replace_all_ascii(&mut bytes, "$ENDDATA", "$enddata");
        replace_all_ascii(&mut bytes, "$P1N", "$p1n");
        replace_all_ascii(&mut bytes, "$P1B", "$p1b");
        replace_all_ascii(&mut bytes, "$P1R", "$p1r");

        let parsed = parse(&bytes).expect("lowercase metadata FCS");
        assert_eq!(parsed.events, vec![vec![42.0]]);
        assert_eq!(parsed.channels[0].short_name, "FSC-A");
        assert_eq!(
            parsed
                .compensation
                .as_ref()
                .map(|matrix| matrix.source_key.as_str()),
            Some("spillover")
        );
    }

    #[test]
    fn parses_standard_metadata_keywords_without_dollar_prefixes() {
        let bytes = build_float_test_fcs(
            vec!["FSC-A", "SSC-A"],
            vec![vec![1.0, 2.0]],
            vec![("SPILL", "2,FSC-A,SSC-A,1,0,0,1")],
            MetadataKeyStyle::NoDollarUppercase,
        );

        let parsed = parse(&bytes).expect("no-dollar metadata FCS");
        assert_eq!(parsed.events, vec![vec![1.0, 2.0]]);
        assert_eq!(parsed.channels[1].short_name, "SSC-A");
        assert_eq!(
            parsed
                .compensation
                .as_ref()
                .map(|matrix| matrix.source_key.as_str()),
            Some("SPILL")
        );
    }

    fn build_test_fcs(
        channels: Vec<&str>,
        rows: Vec<Vec<f64>>,
        extra_metadata: Option<(&str, &str)>,
    ) -> Vec<u8> {
        let extra_metadata = extra_metadata.into_iter().collect::<Vec<_>>();
        build_test_fcs_with_extra_metadata(channels, rows, extra_metadata)
    }

    fn build_test_fcs_with_extra_metadata(
        channels: Vec<&str>,
        rows: Vec<Vec<f64>>,
        extra_metadata: Vec<(&str, &str)>,
    ) -> Vec<u8> {
        build_float_test_fcs(
            channels,
            rows,
            extra_metadata,
            MetadataKeyStyle::StandardUppercase,
        )
    }

    fn build_chained_test_fcs(second_points_to_self: bool) -> (Vec<u8>, usize) {
        let mut second_offset = 0usize;
        loop {
            let first_next = second_offset.to_string();
            let second_next = if second_points_to_self {
                second_offset.to_string()
            } else {
                "0".to_string()
            };
            let first = build_test_fcs_with_extra_metadata(
                vec!["FSC-A"],
                vec![vec![1.0]],
                vec![("$FIL", "first.fcs"), ("$NEXTDATA", first_next.as_str())],
            );
            let second = build_test_fcs_with_extra_metadata(
                vec!["FSC-A"],
                vec![vec![2.0]],
                vec![("$FIL", "second.fcs"), ("$NEXTDATA", second_next.as_str())],
            );
            let actual_second_offset = first.len();
            if actual_second_offset == second_offset {
                let mut bytes = first;
                bytes.extend_from_slice(&second);
                return (bytes, second_offset);
            }
            second_offset = actual_second_offset;
        }
    }

    fn build_three_data_set_fcs_with_relative_second() -> (Vec<u8>, usize, usize) {
        let mut second_offset = 0usize;
        let mut third_relative_offset = 0usize;
        loop {
            let first_next = second_offset.to_string();
            let second_next = third_relative_offset.to_string();
            let first = build_test_fcs_with_extra_metadata(
                vec!["FSC-A"],
                vec![vec![1.0]],
                vec![("$FIL", "first.fcs"), ("$NEXTDATA", first_next.as_str())],
            );
            let second = build_test_fcs_with_extra_metadata(
                vec!["FSC-A"],
                vec![vec![2.0]],
                vec![("$FIL", "second.fcs"), ("$NEXTDATA", second_next.as_str())],
            );
            let third = build_test_fcs_with_extra_metadata(
                vec!["FSC-A"],
                vec![vec![3.0]],
                vec![("$FIL", "third.fcs")],
            );

            let actual_second_offset = first.len();
            let actual_third_relative_offset = second.len();
            if actual_second_offset == second_offset
                && actual_third_relative_offset == third_relative_offset
            {
                let third_offset = second_offset + third_relative_offset;
                let mut bytes = first;
                bytes.extend_from_slice(&second);
                bytes.extend_from_slice(&third);
                return (bytes, second_offset, third_offset);
            }
            second_offset = actual_second_offset;
            third_relative_offset = actual_third_relative_offset;
        }
    }

    #[derive(Clone, Copy)]
    enum MetadataKeyStyle {
        StandardUppercase,
        NoDollarUppercase,
    }

    fn metadata_key(style: MetadataKeyStyle, standard: String) -> String {
        match style {
            MetadataKeyStyle::StandardUppercase => standard,
            MetadataKeyStyle::NoDollarUppercase => standard
                .strip_prefix('$')
                .map(str::to_string)
                .unwrap_or(standard),
        }
    }

    fn build_float_test_fcs(
        channels: Vec<&str>,
        rows: Vec<Vec<f64>>,
        extra_metadata: Vec<(&str, &str)>,
        key_style: MetadataKeyStyle,
    ) -> Vec<u8> {
        let delimiter = '/';
        let event_count = rows.len();
        let parameter_count = channels.len();
        let mut metadata = vec![
            (
                metadata_key(key_style, "$TOT".to_string()),
                event_count.to_string(),
            ),
            (
                metadata_key(key_style, "$PAR".to_string()),
                parameter_count.to_string(),
            ),
            (
                metadata_key(key_style, "$DATATYPE".to_string()),
                "F".to_string(),
            ),
            (
                metadata_key(key_style, "$BYTEORD".to_string()),
                "1,2,3,4".to_string(),
            ),
            (
                metadata_key(key_style, "$MODE".to_string()),
                "L".to_string(),
            ),
            (
                metadata_key(key_style, "$NEXTDATA".to_string()),
                "0".to_string(),
            ),
        ];

        for (index, name) in channels.iter().enumerate() {
            let channel_index = index + 1;
            metadata.push((
                metadata_key(key_style, format!("$P{channel_index}N")),
                (*name).to_string(),
            ));
            metadata.push((
                metadata_key(key_style, format!("$P{channel_index}B")),
                "32".to_string(),
            ));
            metadata.push((
                metadata_key(key_style, format!("$P{channel_index}R")),
                "262144".to_string(),
            ));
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

        set_metadata_value(
            &mut metadata,
            metadata_key(key_style, "$BEGINDATA".to_string()),
            data_start.to_string(),
        );
        set_metadata_value(
            &mut metadata,
            metadata_key(key_style, "$ENDDATA".to_string()),
            data_end.to_string(),
        );
        text = build_text_segment(delimiter, &metadata);
        data_start = text_start + text.len();
        data_end = data_start + data_bytes.len().saturating_sub(1);
        set_metadata_value(
            &mut metadata,
            metadata_key(key_style, "$BEGINDATA".to_string()),
            data_start.to_string(),
        );
        set_metadata_value(
            &mut metadata,
            metadata_key(key_style, "$ENDDATA".to_string()),
            data_end.to_string(),
        );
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

    fn build_ascii_test_fcs(
        channels: Vec<(&str, usize, u64)>,
        rows: Vec<Vec<f64>>,
        include_byte_order: bool,
    ) -> Vec<u8> {
        let delimiter = '/';
        let event_count = rows.len();
        let parameter_count = channels.len();
        let mut metadata = vec![
            ("$TOT".to_string(), event_count.to_string()),
            ("$PAR".to_string(), parameter_count.to_string()),
            ("$DATATYPE".to_string(), "A".to_string()),
            ("$MODE".to_string(), "L".to_string()),
            ("$NEXTDATA".to_string(), "0".to_string()),
        ];
        if include_byte_order {
            metadata.push(("$BYTEORD".to_string(), "1,2,3,4".to_string()));
        }

        for (index, (name, width, range)) in channels.iter().enumerate() {
            let channel_index = index + 1;
            metadata.push((format!("$P{channel_index}N"), (*name).to_string()));
            metadata.push((format!("$P{channel_index}B"), (width * 8).to_string()));
            metadata.push((format!("$P{channel_index}R"), range.to_string()));
        }

        let data_bytes = rows
            .iter()
            .flat_map(|row| {
                assert_eq!(row.len(), channels.len());
                row.iter()
                    .zip(&channels)
                    .flat_map(|(value, (_, width, _))| {
                        let text = format!("{value:>width$.4e}");
                        assert_eq!(text.len(), *width);
                        text.into_bytes()
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();

        let text_start = 58usize;
        let mut text = build_text_segment(delimiter, &metadata);
        let mut data_start = text_start + text.len();
        let mut data_end = data_start + data_bytes.len().saturating_sub(1);

        set_metadata_value(
            &mut metadata,
            "$BEGINDATA".to_string(),
            data_start.to_string(),
        );
        set_metadata_value(&mut metadata, "$ENDDATA".to_string(), data_end.to_string());
        text = build_text_segment(delimiter, &metadata);
        data_start = text_start + text.len();
        data_end = data_start + data_bytes.len().saturating_sub(1);
        set_metadata_value(
            &mut metadata,
            "$BEGINDATA".to_string(),
            data_start.to_string(),
        );
        set_metadata_value(&mut metadata, "$ENDDATA".to_string(), data_end.to_string());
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

    #[derive(Clone, Copy)]
    enum PackedTestStorage {
        GlobalBitStream,
        EventBytePadded,
    }

    fn build_integer_test_fcs(
        channels: Vec<(&str, u32, u64)>,
        rows: Vec<Vec<u64>>,
        byte_order: Endianness,
        storage: PackedTestStorage,
    ) -> Vec<u8> {
        build_integer_test_fcs_with_extra_metadata(channels, rows, byte_order, storage, vec![])
    }

    fn build_integer_test_fcs_with_extra_metadata(
        channels: Vec<(&str, u32, u64)>,
        rows: Vec<Vec<u64>>,
        byte_order: Endianness,
        storage: PackedTestStorage,
        extra_metadata: Vec<(&str, &str)>,
    ) -> Vec<u8> {
        let delimiter = '/';
        let event_count = rows.len();
        let parameter_count = channels.len();
        let mut metadata = vec![
            ("$TOT".to_string(), event_count.to_string()),
            ("$PAR".to_string(), parameter_count.to_string()),
            ("$DATATYPE".to_string(), "I".to_string()),
            (
                "$BYTEORD".to_string(),
                match byte_order {
                    Endianness::Little => "1,2,3,4".to_string(),
                    Endianness::Big => "4,3,2,1".to_string(),
                },
            ),
            ("$MODE".to_string(), "L".to_string()),
            ("$NEXTDATA".to_string(), "0".to_string()),
        ];

        for (index, (name, bits, range)) in channels.iter().enumerate() {
            let channel_index = index + 1;
            metadata.push((format!("$P{channel_index}N"), (*name).to_string()));
            metadata.push((format!("$P{channel_index}B"), bits.to_string()));
            metadata.push((format!("$P{channel_index}R"), range.to_string()));
        }
        for (key, value) in extra_metadata {
            metadata.push((key.to_string(), value.to_string()));
        }

        let bit_widths = channels
            .iter()
            .map(|(_, bits, _)| *bits)
            .collect::<Vec<_>>();
        let data_bytes = pack_integer_rows(&rows, &bit_widths, byte_order, storage);

        let text_start = 58usize;
        let mut text = build_text_segment(delimiter, &metadata);
        let mut data_start = text_start + text.len();
        let mut data_end = data_start + data_bytes.len().saturating_sub(1);

        set_metadata_value(
            &mut metadata,
            "$BEGINDATA".to_string(),
            data_start.to_string(),
        );
        set_metadata_value(&mut metadata, "$ENDDATA".to_string(), data_end.to_string());
        text = build_text_segment(delimiter, &metadata);
        data_start = text_start + text.len();
        data_end = data_start + data_bytes.len().saturating_sub(1);
        set_metadata_value(
            &mut metadata,
            "$BEGINDATA".to_string(),
            data_start.to_string(),
        );
        set_metadata_value(&mut metadata, "$ENDDATA".to_string(), data_end.to_string());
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

    fn pack_integer_rows(
        rows: &[Vec<u64>],
        bit_widths: &[u32],
        byte_order: Endianness,
        storage: PackedTestStorage,
    ) -> Vec<u8> {
        let bits_per_event = bit_widths.iter().map(|bits| *bits as usize).sum::<usize>();
        let event_stride_bits = match storage {
            PackedTestStorage::GlobalBitStream => bits_per_event,
            PackedTestStorage::EventBytePadded => bits_per_event.div_ceil(8) * 8,
        };
        let total_bits = match storage {
            PackedTestStorage::GlobalBitStream => bits_per_event * rows.len(),
            PackedTestStorage::EventBytePadded => event_stride_bits * rows.len(),
        };
        let mut bytes = vec![0u8; total_bits.div_ceil(8)];

        for (event_index, row) in rows.iter().enumerate() {
            assert_eq!(row.len(), bit_widths.len());
            let mut bit_cursor = event_index * event_stride_bits;
            for (value, width) in row.iter().zip(bit_widths) {
                write_packed_integer(&mut bytes, bit_cursor, *width, *value, byte_order);
                bit_cursor += *width as usize;
            }
        }
        bytes
    }

    fn write_packed_integer(
        bytes: &mut [u8],
        start_bit: usize,
        width: u32,
        value: u64,
        byte_order: Endianness,
    ) {
        assert!(width > 0 && width <= 64);
        if width < 64 {
            assert!(value < (1u64 << width));
        }

        for bit_index in 0..width as usize {
            let bit = match byte_order {
                Endianness::Little => (value >> bit_index) & 1,
                Endianness::Big => (value >> (width as usize - 1 - bit_index)) & 1,
            };
            if bit == 0 {
                continue;
            }
            let output_bit = start_bit + bit_index;
            let shift = match byte_order {
                Endianness::Little => output_bit % 8,
                Endianness::Big => 7 - (output_bit % 8),
            };
            bytes[output_bit / 8] |= 1u8 << shift;
        }
    }

    fn replace_all_ascii(bytes: &mut [u8], from: &str, to: &str) {
        assert!(!from.is_empty());
        assert_eq!(from.len(), to.len());
        if from.len() > bytes.len() {
            return;
        }
        let from = from.as_bytes();
        let to = to.as_bytes();
        for index in 0..=bytes.len().saturating_sub(from.len()) {
            if &bytes[index..index + from.len()] == from {
                bytes[index..index + from.len()].copy_from_slice(to);
            }
        }
    }

    fn set_metadata_value(metadata: &mut Vec<(String, String)>, key: String, value: String) {
        if let Some((_, existing_value)) = metadata
            .iter_mut()
            .find(|(existing_key, _)| existing_key == &key)
        {
            *existing_value = value;
            return;
        }
        metadata.push((key, value));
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
