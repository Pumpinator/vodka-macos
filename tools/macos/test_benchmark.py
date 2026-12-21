"""Local save and controller round trips. No real game or profile required."""
from pathlib import Path
import csv
import datetime as dt
import json
import tempfile
import unittest

import benchmark as b
from test_benchmark_score import log


def take():
    yield "build          Series X 1.0.2.1"
    yield "console        Xbox Series X"
    yield "settings frame_generation=off"
    yield "host ray tracing: on"
    yield "2027-01-15T07:59:50Z INFO MetalFX: first frame evaluated input=1920x1080 output=1920x1080"
    yield "2027-01-15T08:00:00Z INFO benchmark begin 999"
    yield "2027-01-15T08:00:00Z INFO macOS frame rates generated=0 dxr_builds_recorded=1"
    yield "2027-01-15T08:00:00Z INFO benchmark pad 999 0 0 1 0 0 0 0"
    yield from log()
    yield "2027-01-15T08:00:06Z INFO benchmark recorded 1"
    yield "2027-01-15T08:00:06Z INFO benchmark end complete"


class Route(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.save = self.home / "data" / "progress"
        self.save.parent.mkdir()
        self.save.write_text("story")

    def record(self):
        return b.Session(self.home, "van", "drive", 36)

    def test_visuals_only_on_replay_and_never_eligible_for_timing(self):
        session = self.record()
        recording = {}
        session.configure(recording, visuals=True)
        self.assertNotIn("LARP_CAPTURE", recording)
        session.reference = {"route": "drive"}
        normal = {}
        session.configure(normal)
        self.assertNotIn("LARP_CAPTURE", normal)
        replay = {"LARP_MACOS_FAST_RCP": "1"}
        session.configure(replay, visuals=True)
        folder = session.run / "visuals"
        self.assertTrue(folder.is_dir())
        self.assertEqual(replay["LARP_CAPTURE"], b.win_path(folder))
        self.assertEqual(replay["LARP_CAPTURE_FULLRES"], "1")
        self.assertEqual(session.experiments["LARP_MACOS_FAST_RCP"], "1")
        result = dict(start="2027-01-15T08:00:00Z", end="2027-01-15T08:00:06Z",
                      comparable=True, reasons=[])
        b.check_conditions(result, session.run / "game.host.jsonl", session.experiments)
        self.assertFalse(result["comparable"])
        self.assertIn("Diagnostic frame capture enabled", result["reasons"])

    def test_frame_export_and_host_evidence_only_during_drive(self):
        session = self.record()
        session.seconds = 6
        session.configure({"LARP_MACOS_RT_REUSE": "1", "LARP_PHOTO_DIR": "private"})
        logfile = session.run / "game.log"
        logfile.write_text("\n".join(take()))
        sidecar = logfile.with_suffix(".host.jsonl")
        sidecar.write_text("".join(json.dumps(dict(utc=f"2027-01-15T08:00:0{t}+00:00",
                         heat=t, pressure=1, compressed=1, competing=[name])) + "\n"
                         for t, name in [(2, "rustc"), (6, "cargo")]))
        session.finish(logfile, "binary")
        report = json.loads((session.destination / session.run.name / "result.json").read_text())
        self.assertEqual(report["experiments"], {"LARP_MACOS_RT_REUSE": "1"})
        result = report["result"]
        self.assertTrue(result["valid"])
        self.assertFalse(result["comparable"])
        self.assertEqual(result["host"]["competing"], ["rustc"])
        self.assertEqual(result["host"]["peaks"]["heat"], 2)
        with (session.destination / session.run.name / "frames.csv").open() as stream:
            frames = list(csv.DictReader(stream))
        self.assertEqual(len(frames), result["frames"])
        self.assertEqual(frames[0]["ms_per_1000_draws"], "")
        self.assertEqual(frames[1]["draws"], "102")
        self.assertAlmostEqual(float(frames[1]["ms_per_1000_draws"]), 33300 / 102, places=4)

    def test_require_active_console_real_frames_and_gameplay(self):
        result, events = b.inspect(take(), "drive", 6, None)
        self.assertTrue(result["valid"], result["reasons"])
        self.assertEqual(events, "0 0 0 1 0 0 0 0\n")
        for before, after in [("Xbox Series X", "Xbox Series S"), ("generated=0", "generated=2"),
                              ("input=1920", "input=1280"), ("recorded=1", "recorded=0"),
                              ("07:59:50", "07:59:59")]:
            result, _ = b.inspect([l.replace(before, after) for l in take()], "drive", 6, None)
            self.assertFalse(result["valid"])

    def test_dropped_inputs_or_interrupted_game(self):
        for before, after in [("pad 999", "pad 1000"), ("recorded 1", "recorded 2"),
                              (" 0 0 1 0", " 0 0 nan 0"), ("settings", "[logging: dropped 1 events]")]:
            with self.assertRaises(ValueError):
                b.extract([l.replace(before, after) for l in take()], 999, 6)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            b.inspect(list(take())[:-1], "drive", 6, None)

    def test_first_pedal_excludes_loading_and_buttons_but_preserves_replay(self):
        events = "0 8 0 0 0 0 0 0\n2000000 0 1 0 0 0 0 0\n"
        lines = [l.replace("08:00:00Z INFO macOS", "08:00:03Z INFO macOS") for l in take()]
        result, replay = b.inspect(lines, "drive", 6, None, events)
        self.assertTrue(result["valid"], result["reasons"])
        self.assertEqual((result["recorded_seconds"], result["seconds"], result["frames"]), (6, 4, 120))
        self.assertEqual(replay, events)
        self.assertEqual(b.movement_offset("500000 0 0 0 0 0.6 0 0", "run"), 0.5)

    def test_fixed_opening_cannot_rescue_a_diverged_drive(self):
        lines = list(take())[:-2]
        for line in log(offset=72):
            plain = b.rates.plain_line(line)
            stamp, text = plain.split(" ", 1)
            later = b.rates.timestamp(stamp) + dt.timedelta(seconds=6)
            lines.append(later.isoformat() + " " + text)
        lines.extend(list(take())[-2:])
        reference, events = b.inspect(lines, "drive", 12, None)
        self.assertTrue(reference["valid"])
        self.assertEqual(reference["opening"]["frames"], 300)
        self.assertEqual(reference["opening"]["draws"]["frames"], 299)
        # Blocked by traffic at t=10, the last two seconds stop matching.
        changed = [s.replace("x=126.000", "x=100.000").replace("x=132.000", "x=90.000")
                    .replace("x=138.000", "x=80.000") for s in lines]
        result, _ = b.inspect(changed, "drive", 12, reference, events)
        self.assertEqual(result["opening_max_drift_m"], 0)
        self.assertEqual(result["opening"], reference["opening"])
        self.assertTrue(result["valid"])
        self.assertFalse(result["comparable"])

    def test_save_isolation_and_retry(self):
        first = self.record()
        (first.data / "progress").write_text("autosave")
        self.assertEqual(self.save.read_text(), "story")
        self.assertEqual((first.seed / "progress").read_text(), "story")
        session = self.record()
        self.assertNotEqual(first.run, session.run)
        with self.assertRaises(ValueError):
            b.Session(self.home, "../data", "drive", 36)
        (self.save.parent/"link").symlink_to(self.save)
        with self.assertRaisesRegex(ValueError, "links"):
            self.record()
