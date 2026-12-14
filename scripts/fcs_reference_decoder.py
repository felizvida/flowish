"""
Minimal, standard-library-only FCS reference decoder used to cross-check the
event values produced by the Rust parser.

This module is deliberately written from the FCS 3.1 specification rather than
ported from ``crates/flowjoish-fcs`` so that the two implementations can catch
each other's mistakes. It only covers the layouts that matter for the corpus
value check: list-mode, byte-aligned integer (``I``), float (``F``) and double
(``D``) data for the first data set in a file. Anything else raises
``ReferenceUnsupported`` so the caller can report the dataset as "not checked"
instead of silently passing it.

Value semantics match flowCore's ``read.FCS(transformation = "linearize")`` and
FlowKit: integer channels whose ``$PnE`` is ``f1,f2`` with ``f1 > 0`` are
decoded as ``10 ** (f1 * x / $PnR) * f2`` (``f2 == 0`` is treated as ``1``).
``$PnE`` is ignored for floating-point data, and ``$PnG`` is not applied.
"""

from __future__ import annotations

import struct
from dataclasses import dataclass
from pathlib import Path


class ReferenceUnsupported(Exception):
    """The file uses a layout the reference decoder intentionally skips."""


@dataclass
class ReferenceDecode:
    data_type: str
    channel_names: list[str]
    events: list[list[float]]
    log_channels: list[int]


def _header_offset(header: bytes, start: int, end: int) -> int:
    text = header[start:end].decode("ascii", errors="replace").strip()
    return int(text) if text else 0


def _parse_text(segment: bytes) -> dict[str, str]:
    if not segment:
        raise ValueError("empty TEXT segment")
    delimiter = segment[0:1]
    body = segment[1:]
    tokens: list[bytes] = []
    current = bytearray()
    index = 0
    while index < len(body):
        byte = body[index : index + 1]
        if byte == delimiter:
            if body[index + 1 : index + 2] == delimiter:
                current += delimiter
                index += 2
                continue
            tokens.append(bytes(current))
            current = bytearray()
            index += 1
            continue
        current += byte
        index += 1
    if current.strip(b"\x00 \r\n"):
        tokens.append(bytes(current))

    metadata: dict[str, str] = {}
    for key_index in range(0, len(tokens) - 1, 2):
        key = tokens[key_index].decode("latin-1").strip().upper()
        value = tokens[key_index + 1].decode("latin-1").strip()
        if key and not key.startswith("$"):
            # Some writers omit the "$" prefix for standard keywords; keep both
            # spellings available without clobbering a real "$" entry.
            metadata.setdefault("$" + key, value)
        metadata[key] = value
    return metadata


def _required_int(metadata: dict[str, str], key: str) -> int:
    value = metadata.get(key)
    if value is None or not value.strip():
        raise ValueError(f"missing {key}")
    return int(value.strip())


def _byte_order(metadata: dict[str, str]) -> str:
    raw = metadata.get("$BYTEORD", "").replace(" ", "")
    if raw in ("1,2,3,4", "1,2"):
        return "<"
    if raw in ("4,3,2,1", "2,1"):
        return ">"
    raise ReferenceUnsupported(f"unsupported $BYTEORD '{raw}'")


def decode_first_data_set(path: Path) -> ReferenceDecode:
    data = path.read_bytes()
    if len(data) < 58:
        raise ValueError("file shorter than FCS header")
    header = data[:58]
    text_start = _header_offset(header, 10, 18)
    text_end = _header_offset(header, 18, 26)
    metadata = _parse_text(data[text_start : text_end + 1])

    if metadata.get("$MODE", "L").upper() != "L":
        raise ReferenceUnsupported("non list-mode data")

    data_type = metadata.get("$DATATYPE", "").strip().upper()
    if data_type not in ("I", "F", "D"):
        raise ReferenceUnsupported(f"$DATATYPE '{data_type}' not covered by reference")

    event_count = _required_int(metadata, "$TOT")
    parameter_count = _required_int(metadata, "$PAR")

    bits: list[int] = []
    ranges: list[float] = []
    amplifications: list[tuple[float, float]] = []
    names: list[str] = []
    for index in range(1, parameter_count + 1):
        names.append(metadata.get(f"$P{index}N", f"P{index}"))
        bits.append(_required_int(metadata, f"$P{index}B"))
        raw_range = metadata.get(f"$P{index}R", "0").strip() or "0"
        ranges.append(float(raw_range))
        raw_amp = metadata.get(f"$P{index}E", "0,0").replace(" ", "") or "0,0"
        parts = raw_amp.split(",")
        if len(parts) != 2:
            raise ValueError(f"invalid $P{index}E '{raw_amp}'")
        amplifications.append((float(parts[0]), float(parts[1])))

    if data_type == "I":
        if any(width % 8 != 0 or width == 0 or width > 64 for width in bits):
            raise ReferenceUnsupported("bit-packed integer data not covered by reference")
        widths = [width // 8 for width in bits]
    elif data_type == "F":
        widths = [4] * parameter_count
    else:
        widths = [8] * parameter_count

    order = _byte_order(metadata)

    event_width = sum(widths)
    needed = event_width * event_count

    # Prefer the HEADER DATA offsets; fall back to TEXT $BEGINDATA/$ENDDATA when
    # the header fields are zero (large files), out of bounds, or too short.
    candidates = [(_header_offset(header, 26, 34), _header_offset(header, 34, 42))]
    if metadata.get("$BEGINDATA", "").strip() and metadata.get("$ENDDATA", "").strip():
        candidates.append(
            (_required_int(metadata, "$BEGINDATA"), _required_int(metadata, "$ENDDATA"))
        )
    data_start = None
    for start, end in candidates:
        if start <= 0 or end < start or end >= len(data):
            continue
        if end - start + 1 < needed:
            continue
        data_start = start
        break
    if data_start is None:
        raise ValueError(f"no DATA segment offsets hold the required {needed} bytes")

    payload = data[data_start : data_start + needed]

    events: list[list[float]] = []
    cursor = 0
    for _ in range(event_count):
        row: list[float] = []
        for width in widths:
            cell = payload[cursor : cursor + width]
            cursor += width
            if data_type == "I":
                value = float(int.from_bytes(cell, "little" if order == "<" else "big"))
            elif data_type == "F":
                value = float(struct.unpack(order + "f", cell)[0])
            else:
                value = float(struct.unpack(order + "d", cell)[0])
            row.append(value)
        events.append(row)

    log_channels: list[int] = []
    if data_type == "I":
        for channel_index, (decades, zero_offset) in enumerate(amplifications):
            if decades <= 0:
                continue
            channel_range = ranges[channel_index]
            if channel_range <= 0:
                raise ValueError(f"log channel {channel_index + 1} has no usable $PnR")
            offset = zero_offset if zero_offset > 0 else 1.0
            log_channels.append(channel_index)
            for row in events:
                row[channel_index] = 10.0 ** (decades * row[channel_index] / channel_range) * offset

    return ReferenceDecode(
        data_type=data_type,
        channel_names=names,
        events=events,
        log_channels=log_channels,
    )


def channel_means(events: list[list[float]]) -> list[float]:
    if not events:
        return []
    totals = [0.0] * len(events[0])
    for row in events:
        for index, value in enumerate(row):
            totals[index] += value
    return [total / len(events) for total in totals]
