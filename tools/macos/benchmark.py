"""A private, reproducible Series X run. Never load a route into regular play."""
import csv
import datetime as dt
import hashlib
import json
from pathlib import Path
import re
import shutil
import time
import tempfile

import benchmark_clocks
import benchmark_score
import host_pressure
import rates


EXPERIMENTS = ("LARP_CARD_TIMES", "LARP_MACOS_NATIVE_F16", "LARP_MACOS_PAGE_READS",
               "LARP_MACOS_DIRECT_RECORDS", "LARP_MACOS_FIRST_USE", "LARP_MACOS_NATIVE_PREWARM",
               "LARP_MACOS_SHARED_PSO", "LARP_SHARPEN_RCAS_TILE", "LARP_MACOS_RT_REUSE",
               "LARP_MACOS_RT_COPIES", "LARP_MACOS_SHARE_STATES", "LARP_BARRIER_PRUNE",
               "LARP_MACOS_FAST_RCP")


def fingerprint(folder):
    digest = hashlib.sha256()
    files = 0
    if folder.is_symlink() or not folder.is_dir():
        raise ValueError("Expected a local save directory")
    for path in sorted(folder.rglob("*")):
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError("The benchmark requires a save without links or special files")
        if path.is_file():
            files += 1
            digest.update(path.relative_to(folder).as_posix().encode() + b"\0")
            digest.update(hashlib.sha256(path.read_bytes()).digest())
    if not files:
        raise ValueError("Play and save once before recording a benchmark")
    return digest.hexdigest()


def extract(lines, start_us, seconds):
    events = []
    last = -1
    expected = None
    for line in lines:
        if "benchmark recorded " in line:
            expected = int(line.split()[-1])
        if "[logging: dropped" in line:
            raise ValueError("Dropped log events while recording")
        if "benchmark pad " not in line:
            continue
        us, *values = line.partition("benchmark pad ")[2].split()
        offset = int(us) - start_us
        if not 0 <= offset < seconds * 1_000_000:
            continue
        if (offset <= last or not events and offset != 0 or len(values) != 7
                or not 0 <= int(values[0]) <= 0x3fff or len(events) >= 100_000
                or any(not (0 if i < 2 else -1) <= float(v) <= 1 for i, v in enumerate(values[1:]))):
            raise ValueError("Malformed gamepad log")
        last = offset
        events.append(f"{offset} {' '.join(values)}\n")
    if not events or len(events) != expected:
        raise ValueError("Incomplete gamepad recording")
    return "".join(events)


def movement_offset(events, route):
    # Keep the recorded timing (including camera and button setup), but
    # exclude time parked before the first deliberate pedal or stick input.
    for row in events.splitlines():
        us, _, lt, rt, x, y, _, _ = row.split()
        effort = max(float(lt), float(rt)) if route == "drive" else float(x)**2 + float(y)**2
        if effort >= (0.25 if route == "drive" else 0.25**2):
            return int(us) / 1_000_000
    raise ValueError("No movement input in recording")


def inspect(lines, route, seconds, reference, playback=None, *, frame_rows=None):
    lines = [rates.plain_line(line) for line in lines]
    starts = [line for line in lines if "benchmark begin " in line]
    if len(starts) != 1 or not any("benchmark end complete" in line for line in lines):
        stop = next((line.partition("benchmark end ")[2].strip() for line in lines if "benchmark end " in line), "game closed")
        raise ValueError(f"Benchmark incomplete ({stop}). No score saved.")
    start = rates.timestamp(starts[0].split()[0]).timestamp()
    start_us = int(starts[0].split()[-1])
    events = playback if playback is not None else extract(lines, start_us, seconds)
    skip = movement_offset(events, route)
    if skip < 0 or seconds - skip < 2:
        raise ValueError("Too little driving or running after the first input")
    result = benchmark_score.score(lines, start + skip, start + seconds, route, reference,
                                   frame_rows=frame_rows)
    result.update(recorded_seconds=seconds, lead_in_seconds=skip,
                  start=dt.datetime.fromtimestamp(start + skip, dt.timezone.utc).isoformat(),
                  end=dt.datetime.fromtimestamp(start + seconds, dt.timezone.utc).isoformat())
    rates_in_run = [line for line in lines if "macOS frame rates " in line
                    and start + skip <= rates.timestamp(line.split()[0]).timestamp() < start + seconds]
    rendered = any("MetalFX: first frame evaluated input=1920x1080 output=1920x1080" in line
                   and rates.timestamp(line.split()[0]).timestamp() <= start - 3 for line in lines)
    if not (any(line.startswith("console ") and "Xbox Series X" in line for line in lines)
            and rendered
            and any("host ray tracing: on" in line for line in lines)
            and any("frame_generation=off" in line for line in lines)
            and any(re.search(r"\bdxr_builds_recorded=[1-9]", line) for line in rates_in_run)
            and all(re.search(r"\bgenerated=0\b", line) for line in rates_in_run)):
        result["valid"] = result["comparable"] = False
        result["reasons"].append("Missing native Series X 1080p hardware RT or frame generation evidence")
    # Traffic can change the route at an intersection. Keep a fixed opening
    # split for diagnosis without changing the complete run's verdict.
    split = benchmark_score.OPENING_SECONDS
    if result["valid"] and result["seconds"] > split:
        opening = benchmark_score.score(lines, start + skip, start + skip + split, route)
        if opening["valid"]:
            result["opening"] = {k: opening[k] for k in (
                "seconds", "frames", "fps", "distance_m", "p95_ms", "p99_ms", "worst_ms",
                "over_250_ms", "over_1000_ms", "draws")}
    return result, events


def check_conditions(result, path, experiments):
    """Keep standalone scores when a profiler or another app could affect timing."""
    report = dict(start=result["start"], end=result["end"], worst_logged=[])
    try:
        host_pressure.correlate(path, report, benchmark=True)
    except (OSError, ValueError, TypeError, KeyError):
        result["host"] = None
    else:
        result["host"] = report["host"]
    host = result["host"]
    if not host or not host["process_samples"]:
        result["reasons"].append("Host process sampling unavailable")
    elif host["competing"]:
        result["reasons"].append("Other processes observed during gameplay: " + ", ".join(host["competing"]))
    if experiments.get("LARP_CARD_TIMES") == "1":
        result["reasons"].append("GPU timing diagnostic enabled")
    if experiments.get("VODKA_BENCHMARK_VISUALS") == "1":
        result["reasons"].append("Diagnostic frame capture enabled")
    if result["reasons"]:
        result["comparable"] = False


def win_path(path):
    return "Z:" + str(path).replace("/", "\\")


def file_digest(path):
    """Detect accidental edits to a recorded input file before playing it."""
    if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= 16_000_000:
        raise ValueError(f"Missing or invalid benchmark file {path}")
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Session:
    def __init__(self, home, name, record, seconds):
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}", name):
            raise ValueError("Use a simple benchmark name containing only letters, numbers, - and _")
        root = home / "benchmarks"
        self.destination = self.folder = root / name
        if root.is_symlink() or self.folder.is_symlink():
            raise ValueError("Benchmark folders cannot be links")
        root.mkdir(mode=0o700, exist_ok=True)
        if record:
            if self.destination.exists():
                raise ValueError("Recording already exists. Choose another --name to keep both.")
            # Publishing a route is the last step. Interrupted takes never
            # occupy the requested name or replace a known working route.
            self.folder = Path(tempfile.mkdtemp(dir=root, prefix=".take-"))
        self.pad = self.folder / "route.pad"
        self.seed = self.folder / "seed"
        self.receipt = self.folder / "reference.json"
        self.reference = None
        self.experiments = {}
        if record:
            self.seconds = seconds if seconds is not None else 36
            if not 10 <= self.seconds <= 600 or record not in ("drive", "run"):
                raise ValueError("Choose drive or run and a duration of 10 to 600 seconds")
            self.route = record
            self.seed_hash = fingerprint(home / "data")
            shutil.copytree(home / "data", self.seed)
        else:
            if seconds is not None:
                raise ValueError("Replay uses the recorded duration. Omit --seconds.")
            if not self.receipt.is_file():
                raise ValueError(f"No recording named {name}. Use --benchmark --record drive --name {name} first.")
            file_digest(self.receipt)
            saved = json.loads(self.receipt.read_text())
            if saved.get("version") != 1 or file_digest(self.pad) != saved.get("pad_sha256"):
                raise ValueError("Recording format or input file changed")
            self.reference = saved["result"]
            self.route = self.reference["route"]
            if "recorded_seconds" not in self.reference:
                raise ValueError("This route predates driving-only timing. Record again under a new --name.")
            self.seconds = int(self.reference["recorded_seconds"])
            self.seed_hash = saved["seed_sha256"]
            if (not self.reference["valid"] or self.route not in ("run", "drive")
                    or not 10 <= self.seconds <= 600 or self.seconds != self.reference["recorded_seconds"]):
                raise ValueError("Invalid benchmark reference")
        if fingerprint(self.seed) != self.seed_hash:
            raise ValueError("The starting save has changed")
        self.run = self.folder / f"run-{time.time_ns()}"
        self.run.mkdir(mode=0o700)
        self.data = self.run / "data"
        shutil.copytree(self.seed, self.data)
        if fingerprint(self.data) != self.seed_hash:
            raise ValueError("Benchmark save copy failed verification")

    def configure(self, env, *, visuals=False):
        self.experiments = {k: env[k] for k in EXPERIMENTS if env.get(k) in ("0", "1")}
        if env.get("LARP_CARD_TIMES") not in (None, "", "0"):
            self.experiments["LARP_CARD_TIMES"] = "1"
        env.update(LARP_MACOS_BENCHMARK="1", LARP_HITCH_MS="1", LARP_MACOS_ROUTE=self.route,
                   LARP_MACOS_ROUTE_SECONDS=str(self.seconds))
        if self.reference is None:
            env["LARP_MACOS_RECORD_PAD"] = "1"
            action = "Record"
        else:
            env["LARP_MACOS_ROUTE_FILE"] = win_path(self.pad)
            if visuals:
                # GPU readbacks change the submission path. Keep screenshots in
                # this replay's private folder and exclude its timings from A/B.
                folder = self.run / "visuals"
                folder.mkdir()
                self.experiments["VODKA_BENCHMARK_VISUALS"] = "1"
                env.update(LARP_CAPTURE=win_path(folder), LARP_CAPTURE_FULLRES="1",
                           LARP_CAPTURE_WORLD="1", LARP_CAPTURE_WORLD_EVERY="150")
            action = "Replay"
        print(f"{action} • {self.route} • {self.seconds} seconds • separate save copy", flush=True)

    def finish(self, log, binary):
        with log.open(errors="replace") as stream:
            lines = list(map(rates.plain_line, stream))
        playback = self.pad.read_text() if self.reference else None
        frames = []
        result, events = inspect(lines, self.route, self.seconds, self.reference, playback, frame_rows=frames)
        check_conditions(result, log.with_suffix(".host.jsonl"), self.experiments)
        benchmark_clocks.summarize(log, result)
        with (self.run / "frames.csv").open("x", newline="") as stream:
            writer = csv.DictWriter(stream, ("seconds", "frame_ms", "draws", "whole_frame", "ms_per_1000_draws"))
            writer.writeheader()
            writer.writerows(frames)
        report = dict(version=1, binary_sha256=binary, seed_sha256=self.seed_hash,
                      experiments=self.experiments, result=result)
        if self.reference is None and result["valid"]:
            with self.pad.open("x") as f:
                f.write(events)
            report.update(pad_sha256=file_digest(self.pad), events=len(events.splitlines()))
            with self.receipt.open("x") as f:
                json.dump(report, f, indent=2)
        report_path = self.run / "result.json"
        with report_path.open("x") as f:
            json.dump(report, f, indent=2)
        if self.reference is None and result["valid"]:
            if self.destination.exists() or self.destination.is_symlink():
                raise ValueError("Recording name was taken while the game was running")
            self.folder.rename(self.destination)
            report_path = self.destination / self.run.name / report_path.name
        draws = result["draws"]
        if "clocks" in result:
            clocks = result["clocks"]
            print(f"GPU median {clocks['gpu_mhz']['median']:,.0f} MHz • "
                  f"{clocks['gpu_active']['median']:.1%} active • "
                  f"{clocks['samples']} clock samples", flush=True)
        if draws["frames"]:
            print(f"{draws['mean_draws_per_frame']:,.0f} draws/frame • "
                  f"{draws['ms_per_1000_draws']:.3f} ms per 1,000 draws • "
                  f"{draws['frames']} whole frames with draws", flush=True)
        print(f"Scored {result['seconds']:.2f} s after {result['lead_in_seconds']:.2f} s of setup. "
              f"{result['fps']:.2f} native FPS • {result['distance_m']:.0f} m • "
              f"p95 {result['p95_ms']:.1f} ms • p99 {result['p99_ms']:.1f} ms • "
              f"worst {result['worst_ms']:.1f} ms\n"
              f"Over 250 ms: {result['over_250_ms']}    Over 1 s: {result['over_1000_ms']}\n"
              f"Report: {report_path}", flush=True)
        if not result["valid"]:
            raise ValueError("Unscored benchmark. " + ". ".join(result["reasons"]))
        if not result["comparable"]:
            print("Keep as a standalone run. " + ". ".join(result["reasons"]))
        elif self.reference is not None:
            print("Route matches reference.")
