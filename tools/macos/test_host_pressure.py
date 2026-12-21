"""Host telemetry can be absent, partially written or reset while sampling."""
from pathlib import Path
import json
import tempfile
import unittest
from unittest.mock import patch

import host_pressure as hp


class Pressure(unittest.TestCase):
    def test_competitors_are_limited_to_known_process_names(self):
        with patch.object(hp.subprocess, "check_output", return_value=b" rustc\nPengVin.exe\nrustc\nother\n"):
            self.assertEqual(hp.competing(), ["pengvin.exe", "rustc"])
        with patch.object(hp.subprocess, "check_output", side_effect=OSError):
            self.assertIsNone(hp.competing())

    def test_disabled_monitor_does_not_launch_a_sampler(self):
        with patch.object(hp.threading, "Thread") as worker:
            with hp.monitor(None, False):
                pass
            worker.assert_not_called()

    def test_bracket_hitches_without_bridging_gaps_or_counter_resets(self):
        def utc(seconds):
            return f"2026-12-18T22:30:{seconds:09.6f}+00:00"

        def row(seconds, heat, swap, pressure):
            return json.dumps(dict(utc=utc(seconds), heat=heat, pressure=pressure,
                                   swap_in=None, swap_out=swap * 2**20, compressed=2**30)) + "\n"

        hitches = [dict(when=utc(s)) for s in (1.5, 2.5, 3.5)]
        report = dict(start=utc(1), end=utc(5), worst_logged=hitches)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"play.host.jsonl"
            path.write_text(row(0, 4, 0, 4) + row(1, 1, 1, 1) + row(2, 2, 10, 2)
                            + row(3, None, 0, None) + row(6, 4, 17, 4) + '{"utc":')
            hp.correlate(path, report)
        self.assertEqual(report["host"], dict(samples=3, peaks=dict(heat=2, pressure=2, compressed=2**30)))
        self.assertEqual(hitches[0]["host"]["swap_out_mib"], 9)
        self.assertIsNone(hitches[0]["host"]["swap_in_mib"])
        self.assertIsNone(hitches[1]["host"]["swap_out_mib"])
        self.assertIsNone(hitches[1]["host"]["heat"])
        self.assertNotIn("host", hitches[2])

    def test_no_samples_are_reported_as_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"play.host.jsonl"
            path.touch()
            report = dict(start="2026-12-19T00:00:00+00:00", end="2026-12-19T00:00:10+00:00", worst_logged=[])
            hp.correlate(path, report)
            self.assertEqual(report["host"], dict(samples=0, peaks={}))
