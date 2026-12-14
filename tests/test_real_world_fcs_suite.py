import importlib.util
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = REPO_ROOT / "scripts" / "real_world_fcs_suite.py"
MODULE_SPEC = importlib.util.spec_from_file_location(
    "real_world_fcs_suite", MODULE_PATH
)
assert MODULE_SPEC is not None
assert MODULE_SPEC.loader is not None
real_world_fcs_suite = importlib.util.module_from_spec(MODULE_SPEC)
MODULE_SPEC.loader.exec_module(real_world_fcs_suite)


def cargo_fallback_result(dataset_path: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(
        args=[
            "cargo",
            "run",
            "-q",
            "-p",
            "flowjoish-cli",
            "--",
            "inspect-fcs-json",
            str(dataset_path),
        ],
        returncode=0,
        stdout='{"status":"ok"}\n',
        stderr="",
    )


class RunCliTests(unittest.TestCase):
    def test_falls_back_to_cargo_when_binary_is_stale(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            cli_path = Path(temp_dir) / "flowjoish-cli"
            cli_path.write_text("", encoding="utf-8")
            dataset_path = Path(temp_dir) / "sample.fcs"
            dataset_path.write_text("", encoding="utf-8")
            cargo_fallback = cargo_fallback_result(dataset_path)

            with mock.patch.object(
                real_world_fcs_suite.subprocess,
                "run",
                return_value=cargo_fallback,
            ) as run_mock:
                with mock.patch.object(
                    real_world_fcs_suite,
                    "cli_binary_is_stale",
                    return_value=True,
                ):
                    result = real_world_fcs_suite.run_cli(cli_path, dataset_path)

        self.assertEqual(result, cargo_fallback)
        self.assertEqual(run_mock.call_count, 1)
        self.assertEqual(run_mock.call_args.args[0], cargo_fallback.args)

    def test_falls_back_to_cargo_when_current_binary_lacks_json_subcommand(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            cli_path = Path(temp_dir) / "flowjoish-cli"
            cli_path.write_text("", encoding="utf-8")
            dataset_path = Path(temp_dir) / "sample.fcs"
            dataset_path.write_text("", encoding="utf-8")

            stale_binary = subprocess.CompletedProcess(
                args=[str(cli_path), "inspect-fcs-json", str(dataset_path)],
                returncode=1,
                stdout="",
                stderr="usage: flowjoish-cli <inspect-fcs|demo-replay> [args]\n",
            )
            cargo_fallback = cargo_fallback_result(dataset_path)

            with mock.patch.object(
                real_world_fcs_suite.subprocess,
                "run",
                side_effect=[stale_binary, cargo_fallback],
            ) as run_mock:
                with mock.patch.object(
                    real_world_fcs_suite,
                    "cli_binary_is_stale",
                    return_value=False,
                ):
                    result = real_world_fcs_suite.run_cli(cli_path, dataset_path)

        self.assertEqual(result, cargo_fallback)
        self.assertEqual(run_mock.call_count, 2)
        self.assertEqual(
            run_mock.call_args_list[0].args[0],
            [str(cli_path), "inspect-fcs-json", str(dataset_path)],
        )
        self.assertEqual(run_mock.call_args_list[1].args[0], cargo_fallback.args)

    def test_does_not_fallback_on_real_parser_error(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            cli_path = Path(temp_dir) / "flowjoish-cli"
            cli_path.write_text("", encoding="utf-8")
            dataset_path = Path(temp_dir) / "sample.fcs"
            dataset_path.write_text("", encoding="utf-8")

            parser_error = subprocess.CompletedProcess(
                args=[str(cli_path), "inspect-fcs-json", str(dataset_path)],
                returncode=1,
                stdout="",
                stderr="failed to parse FCS: TEXT segment did not terminate cleanly\n",
            )

            with mock.patch.object(
                real_world_fcs_suite.subprocess,
                "run",
                return_value=parser_error,
            ) as run_mock:
                with mock.patch.object(
                    real_world_fcs_suite,
                    "cli_binary_is_stale",
                    return_value=False,
                ):
                    result = real_world_fcs_suite.run_cli(cli_path, dataset_path)

        self.assertEqual(result, parser_error)
        self.assertEqual(run_mock.call_count, 1)

    def test_detects_cli_binary_older_than_parser_sources(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            temp_root = Path(temp_dir)
            cli_path = temp_root / "flowjoish-cli"
            source_path = temp_root / "lib.rs"
            cli_path.write_text("", encoding="utf-8")
            source_path.write_text("", encoding="utf-8")
            older = 1_700_000_000
            newer = older + 10

            with mock.patch.object(
                real_world_fcs_suite,
                "CLI_STALENESS_FILES",
                [source_path],
            ):
                with mock.patch.object(real_world_fcs_suite, "CLI_STALENESS_ROOTS", []):
                    os.utime(cli_path, (older, older))
                    os.utime(source_path, (newer, newer))
                    self.assertTrue(real_world_fcs_suite.cli_binary_is_stale(cli_path))

                    os.utime(cli_path, (newer + 10, newer + 10))
                    self.assertFalse(real_world_fcs_suite.cli_binary_is_stale(cli_path))


class FallbackPredicateTests(unittest.TestCase):
    def test_usage_without_new_subcommand_triggers_fallback(self) -> None:
        stale_binary = subprocess.CompletedProcess(
            args=["flowjoish-cli"],
            returncode=1,
            stdout="",
            stderr="usage: flowjoish-cli <inspect-fcs|demo-replay> [args]\n",
        )

        self.assertTrue(real_world_fcs_suite.should_fallback_to_cargo(stale_binary))

    def test_usage_with_new_subcommand_does_not_trigger_fallback(self) -> None:
        current_binary = subprocess.CompletedProcess(
            args=["flowjoish-cli"],
            returncode=1,
            stdout="",
            stderr="usage: flowjoish-cli <inspect-fcs|inspect-fcs-json|demo-replay> [args]\n",
        )

        self.assertFalse(real_world_fcs_suite.should_fallback_to_cargo(current_binary))


def build_integer_fcs(
    channels: list[tuple[str, int, str]], rows: list[list[int]]
) -> bytes:
    """Tiny 16-bit little-endian integer FCS 3.1 file. channels = (name, range, $PnE)."""
    data = b"".join(
        value.to_bytes(2, "little") for row in rows for value in row
    )
    metadata = [
        ("$TOT", str(len(rows))),
        ("$PAR", str(len(channels))),
        ("$DATATYPE", "I"),
        ("$BYTEORD", "1,2,3,4"),
        ("$MODE", "L"),
        ("$NEXTDATA", "0"),
    ]
    for index, (name, channel_range, amplification) in enumerate(channels, start=1):
        metadata += [
            (f"$P{index}N", name),
            (f"$P{index}B", "16"),
            (f"$P{index}R", str(channel_range)),
            (f"$P{index}E", amplification),
        ]
    text = ("/" + "".join(f"{key}/{value}/" for key, value in metadata)).encode("ascii")
    text_start = 58
    text_end = text_start + len(text) - 1
    data_start = text_end + 1
    data_end = data_start + len(data) - 1
    header = b"FCS3.1    " + b"".join(
        str(value).rjust(8).encode("ascii")
        for value in (text_start, text_end, data_start, data_end, 0, 0)
    )
    return header + text + data


class ReferenceDecoderTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.path = Path(self.temp_dir.name) / "log.fcs"
        self.path.write_bytes(
            build_integer_fcs(
                [("FSC-H", 1024, "0,0"), ("FL1-H", 1024, "4,0"), ("FL2-H", 1024, "2,2")],
                [[100, 0, 512], [200, 256, 1023]],
            )
        )

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def test_decodes_log_amplified_integer_channels(self) -> None:
        decoded = real_world_fcs_suite.fcs_reference_decoder.decode_first_data_set(self.path)

        self.assertEqual(decoded.data_type, "I")
        self.assertEqual(decoded.log_channels, [1, 2])
        self.assertEqual(decoded.events[0][0], 100.0)
        self.assertAlmostEqual(decoded.events[0][1], 1.0)
        self.assertAlmostEqual(decoded.events[0][2], 20.0)
        self.assertAlmostEqual(decoded.events[1][1], 10.0)
        self.assertAlmostEqual(decoded.events[1][2], 199.10257218317003)

    def test_value_check_accepts_matching_digest(self) -> None:
        decoded = real_world_fcs_suite.fcs_reference_decoder.decode_first_data_set(self.path)
        actual = {
            "event_digest": {
                "log_amplified_channels": [2, 3],
                "preview_events": decoded.events,
                "channel_means": real_world_fcs_suite.fcs_reference_decoder.channel_means(
                    decoded.events
                ),
            }
        }

        mismatches, note = real_world_fcs_suite.compare_event_values(actual, self.path)

        self.assertEqual(note, "checked")
        self.assertEqual(mismatches, [])

    def test_value_check_flags_raw_channel_numbers(self) -> None:
        # What the parser used to emit: log channels left as channel numbers.
        actual = {
            "event_digest": {
                "log_amplified_channels": [],
                "preview_events": [[100.0, 0.0, 512.0], [200.0, 256.0, 1023.0]],
                "channel_means": [150.0, 128.0, 767.5],
            }
        }

        mismatches, note = real_world_fcs_suite.compare_event_values(actual, self.path)

        self.assertEqual(note, "checked")
        self.assertTrue(any("log_amplified_channels" in m for m in mismatches))
        self.assertTrue(any("preview_events[0][FL1-H]" in m for m in mismatches))
        self.assertTrue(any("channel_means[FL2-H]" in m for m in mismatches))
        self.assertFalse(any("[FSC-H]" in m for m in mismatches))

    def test_value_check_reports_missing_digest(self) -> None:
        mismatches, note = real_world_fcs_suite.compare_event_values({}, self.path)

        self.assertEqual(note, "checked")
        self.assertEqual(mismatches, ["event_digest missing from inspect-fcs-json output"])


if __name__ == "__main__":
    unittest.main()
