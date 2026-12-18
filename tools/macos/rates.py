#!/usr/bin/env python3
"""Measure startup or a gameplay interval from a VODKA macOS log."""
import argparse
import datetime as dt
import math
import re
import statistics
from pathlib import Path

HITCH_KEYS = ("over_100ms", "over_250ms", "over_500ms", "over_1s")
STORAGE = re.compile(
    r"dstorage requests, last (\d+(?:\.\d+)?) s: (\d+) "
    r"\((\d+(?:\.\d+)?) MB of destination; file sources \d+, memory \d+\), failed (\d+)\b"
)


class GPUFailure(ValueError):
    """Present can still return S_OK after Metal has stopped executing work."""


def timestamp(value):
    # Apple's Python 3.9 needs three or six fractional digits.
    value = re.sub(r"\.(\d{1,5})(?=Z|[+-]|$)", lambda m: "." + m[1].ljust(6, "0"), value)
    return dt.datetime.fromisoformat(value.replace("Z", "+00:00"))


SGR = re.compile(r"\x1b\[[0-9;:]*m")


def plain_line(line):
    """Terminal tracing can style the timestamp, field name and equals sign separately."""
    return SGR.sub("", line) if "\x1b" in line else line


def checked_lines(lines):
    # Metal diagnostics have no timestamps. Reject even a sample starting
    # after the fault. The caller stops reading at the last requested sample.
    for line in lines:
        line = plain_line(line)
        if any(marker in line for marker in (
            "Metal progress probe: repeated stale GPU writes",
            "MTL4 completion error", "kIOGPUCommandBufferCallbackError",
            "host GPU failure:", "DXGI_ERROR_DEVICE_REMOVED", "DXGI_ERROR_DEVICE_HUNG",
        )):
            raise GPUFailure("GPU failure before or during the selected interval. Use a clean run")
        yield line


def startup(lines):
    """First occurrence of each milestone, relative to the Wine host banner."""
    interpolation = "macOS frame interpolation succeeded"
    streaming = "pipelines: quick start predictions queued during streaming"
    look = "LookInputBlock camera-look lock state changed locked="
    markers = {
        "host pipeline workers: started": "Pipeline workers started",
        "macOS quick start: confirming Player A once": "Player A auto-confirmed",
        "render phases are built": "Render phases ready",
        streaming: "Streaming prewarm stopped",
        **{f"{backend}: first frame evaluated": "First upscaler evaluation"
           for backend in ("DLSS", "MetalFX", "FSR 4")},
        interpolation: "First successful interpolation",
    }
    origin = None
    locked = False
    first_pair = None
    for line in checked_lines(lines):
        banner = "vodka: host: Wine " in line
        marker = next((key for key in markers if key in line), None)
        batch = STORAGE.search(line) if "dstorage requests," in line else None
        if first_pair is None and not banner and not marker and look not in line and not batch:
            continue
        try:
            stamp = timestamp(line.split()[0])
        except (IndexError, ValueError):
            continue
        if stamp.tzinfo is None:
            continue
        if banner:
            if origin is not None:
                raise ValueError("Multiple launches in one log")
            origin = stamp
        elif origin is not None:
            elapsed = (stamp - origin).total_seconds()
            if elapsed < 0:
                raise ValueError("Startup timestamp precedes the Wine banner")
            # Loading briefly unlocks the camera even before the world is
            # rendered. Follow only a lock spanning the first generated pair.
            if first_pair is not None:
                if elapsed - first_pair > 30:
                    return
                if look + "false" in line:
                    if elapsed >= first_pair:
                        yield elapsed, "Camera look unlocked after interpolation"
                    return
                continue
            if batch:
                # A batch can cross the account prompt. Retain its time
                # window instead of attributing the entire batch to a phase.
                yield elapsed, (f"DirectStorage last {batch[1]}s: {int(batch[2]):,} requests, "
                                f"{batch[3]} MB destination, {batch[4]} failed")
                continue
            if look in line:
                locked = look + "true" in line
                continue
            label = markers.pop(marker)
            if marker == "render phases are built":
                hold = re.search(r"\bms=(\d+)\b", line)
                if hold:
                    label += f" (includes {int(hold[1]) / 1000:.2f}s pipeline hold)"
            elif marker == streaming:
                admitted = re.search(r"\badmitted=(\d+)\b", line)
                replayed = re.search(r"\breplayed=(\d+)\b", line)
                if admitted and replayed and int(replayed[1]):
                    label += (f" ({int(admitted[1]):,} jobs queued, "
                              f"including {int(replayed[1]):,} recovered)")
                elif admitted:
                    label += f" ({int(admitted[1]):,} predictions queued)"
            yield elapsed, label
            if marker == interpolation:
                if not locked:
                    return
                first_pair = elapsed
    if origin is None:
        raise ValueError("Missing Wine host banner")


def hud_batch(line):
    """Metal logs a frame number, two memory totals, then interval/GPU time pairs."""
    _, marker, payload = line.partition("metal-HUD: ")
    if not marker:
        return None
    fields = payload.strip().split(",")
    if len(fields) < 5 or len(fields) % 2 == 0 or not fields[0].isdigit():
        return None
    try:
        values = [float(x) for x in fields[1:]]
    except ValueError:
        return None
    if not all(math.isfinite(x) and x >= 0 for x in values):
        return None
    intervals = values[2::2]
    if min(intervals) <= 0:
        return None
    return int(fields[0]), intervals


def queue_summary(rows):
    """Weight the runtime's per-frame averages by game frames, including slow samples."""
    frames = sum(n for n, _ in rows)
    if not frames or any("queues_empty_avg_ms" not in fields for _, fields in rows):
        return ["Queue timing unavailable for the full interval"]

    def average(key):
        return sum(n * float(fields[key]) for n, fields in rows) / frames

    empty = average("queues_empty_avg_ms")
    result = [f"Both host queues empty {empty:.2f} ms/game frame"]
    if all("empty_while_submitting_avg_ms" in f and "submit_gpu_wait_avg_ms" in f for _, f in rows):
        working = average("empty_while_submitting_avg_ms")
        waiting = average("submit_gpu_wait_avg_ms")
        result.append(f"  Of that, submitter working {working:.2f} ms/game frame")
        result.append(f"Submitter waiting for GPU {waiting:.2f} ms/game frame (separate counter)")
    return result


def draw_summary(rows, low, high):
    """Treat draws/frame as a sample average. Keep the full run in the main report."""
    if not rows or any(draws is None for _, draws, _ in rows):
        return ["Draw counts unavailable for the full interval"]
    below = above = included = outside = longest = 0.0
    frames = presents = 0
    for seconds, draws, counts in rows:
        if low <= draws <= high:
            included += seconds
            frames += counts[0]
            presents += counts[1] + counts[2]
            outside = 0.0
        else:
            if draws < low:
                below += seconds
            else:
                above += seconds
            outside += seconds
            longest = max(longest, outside)
    total = included + below + above
    result = [
        f"Intervals averaging {low}-{high} draws/frame covered {included:.2f}s "
        f"({included / total:.1%}), below {below:.2f}s, above {above:.2f}s",
        f"Longest stretch outside draw range {longest:.2f}s",
    ]
    if included:
        result.append(f"In range only, {frames / included:.2f} native FPS, "
                      f"{presents / included:.2f} successful presents/s")
    return result


def samples(lines, start, hud=None, audio=None, queues=None, draws=None):
    # Metal HUD timestamps are local to the recording Mac. Use the log
    # order between accepted rate samples, dropping the first HUD batch
    # in that window because it can reach back into loading.
    in_window = False
    previous_hud = None
    clock_failed = False
    for line in checked_lines(lines):
        if queues is not None and "card's clock: no thread" in line:
            # A failed watcher can leave the counters at zero for the whole run.
            clock_failed = True
        if audio is not None and any(s in line for s in ("audio timing", "spatial_fallback:", "hitch: frame interval")):
            audio.append(line)
        if hud is not None and in_window and "metal-HUD: " in line:
            batch = hud_batch(line)
            if batch:
                number, intervals = batch
                if previous_hud is None:
                    previous_hud = number
                elif number > previous_hud:
                    hud.extend(intervals)
                    previous_hud = number
        if "macOS frame rates " not in line:
            continue
        fields = dict(re.findall(r"(\w+)=([\d.]+)", line))
        if not {"frames", "seconds", "real", "generated", "dxr_builds_recorded"} <= fields.keys():
            continue  # Interrupted write at the end of a log.
        end = timestamp(line.split()[0])
        seconds = float(fields["seconds"])
        if seconds <= 0 or not math.isfinite(seconds):
            continue
        if end - dt.timedelta(seconds=seconds) < start:
            continue
        counts = [int(fields[key]) for key in ("frames", "real", "generated", "dxr_builds_recorded")]
        hitches = [int(fields[k]) for k in HITCH_KEYS] if all(k in fields for k in HITCH_KEYS) else None
        if queues is not None:
            queues.append((counts[0], {} if clock_failed else fields))
        if draws is not None:
            value = fields.get("draws_per_frame", "")
            draws.append((seconds, int(value) if value.isdigit() else None, counts))
        in_window = True
        yield end, seconds, counts, hitches


def below_target(intervals, target):
    """Return total and longest contiguous seconds in below-target samples."""
    total = longest = streak = 0.0
    for seconds, count in intervals:
        if count / seconds < target:
            total += seconds
            streak += seconds
            longest = max(longest, streak)
        else:
            streak = 0.0
    return total, longest


def audio_summary(lines, start, end):
    """Use report boundaries, since counters cover the time since the preceding report."""
    outputs = []
    hitches = []
    previous = None
    batches = 0
    for line in lines:
        try:
            time = timestamp(line.split()[0])
        except (IndexError, ValueError):
            continue
        if time.tzinfo is None or not start <= time <= end:
            continue
        if "spatial_fallback:" in line:
            if any(s in line for s in ("set up its spatial output", "selected stereo on", "recovered spatial audio")):
                outputs.append(time)
        elif "hitch: frame interval" in line:
            match = re.search(r"\bdt_ms=(\d+(?:\.\d+)?)\b", line)
            if match and float(match[1]) > 100:
                hitches.append((time, float(match[1])))
        elif "audio timing" in line:
            counts = dict(re.findall(r"(\w+)=(\d+)\b", line))
            try:
                counts.setdefault("xma_peak", "n/a")  # Older diagnostic logs omit this field.
                data = (
                    "Opus >5.33ms {opus_over_block}/{opus} max {opus_max_us}us errors {opus_failed}, "
                    "DSP >5.33ms {dsp_over_block}/{dsp} max {dsp_max_us}us errors {dsp_failed} "
                    "overlaps {dsp_overlap}, XMA empty {xma_empty}/{xma_reads} bad {xma_bad} peak {xma_peak} "
                    "max pass/rest {xma_pass_us}/{xma_rest_us}us"
                ).format_map(counts)
            except KeyError:
                previous = None  # A partial report cannot bound the next sample.
                continue
            begin, previous = previous, time
            if begin is None or begin >= time:
                continue
            batches += 1
            slow = sum(begin < t <= time for t, _ in hitches)
            yield f"Audio through {time.isoformat()} ({(time - begin).total_seconds():.2f}s) {data}, frames >100ms {slow}"
    if not batches:
        yield "No complete audio intervals. Use LARP_AUDIO_TIMING=1 and select at least 15 seconds."
    for output in outputs:
        overlap = max((ms for t, ms in hitches if 0 <= (t - output).total_seconds() * 1000 <= ms), default=None)
        detail = f" during a {overlap:.1f}ms frame" if overlap else ""
        yield f"Audio output initialized at {output.isoformat()}{detail}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--start", help="UTC time in gameplay, e.g. 2026-12-12T21:10:00Z")
    mode.add_argument("--startup", action="store_true", help="show startup milestones since the Wine host banner")
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--target-fps", type=float, help="measure time below a game FPS target and its 2x present rate")
    parser.add_argument("--audio", action="store_true", help="compare audio reports and long frames in the selected interval")
    parser.add_argument("--queues", action="store_true", help="show host queue and submission times per game frame")
    parser.add_argument("--draw-range", nargs=2, type=int, metavar=("MIN", "MAX"),
                        help="also report coverage and rates for intervals in this inclusive draws/frame range")
    args = parser.parse_args()
    if args.draw_range and (args.startup or not 0 <= args.draw_range[0] <= args.draw_range[1]):
        parser.error("--draw-range needs --start and 0 <= MIN <= MAX")
    if args.queues and args.startup:
        parser.error("--queues needs --start")
    if args.audio and args.startup:
        parser.error("--audio needs --start")
    if args.target_fps is not None:
        if args.startup or not math.isfinite(args.target_fps) or args.target_fps <= 0:
            parser.error("--target-fps needs --start and a positive finite FPS value")
    if args.startup:
        with args.log.open(errors="replace") as log:
            try:
                events = list(startup(log))
            except ValueError as error:
                parser.error(str(error))
        if not events:
            parser.error("No startup milestones recorded")
        print("Elapsed from Wine host banner")
        for elapsed, label in events:
            print(f"{elapsed:7.2f}s  {label}")
        return
    start = timestamp(args.start)
    if start.tzinfo is None or not math.isfinite(args.seconds) or args.seconds <= 0:
        parser.error("Supply an explicit time zone and a positive duration")
    duration = 0
    intervals = []
    hud = []
    audio = [] if args.audio else None
    queues = [] if args.queues else None
    draws = [] if args.draw_range else None
    totals = [0] * 4
    hitches = [0] * len(HITCH_KEYS)
    previous = None
    with args.log.open(errors="replace") as log:
        for end, seconds, counts, slow in samples(log, start, hud, audio, queues, draws):
            if previous and abs((end - previous).total_seconds() - seconds) > 0.25:
                parser.error("Noncontiguous samples. Select an uninterrupted run")
            if previous is None:
                first = end - dt.timedelta(seconds=seconds)
            previous = end
            duration += seconds
            totals = [a + b for a, b in zip(totals, counts)]
            hitches = [a + b for a, b in zip(hitches, slow)] if hitches and slow else None
            intervals.append((seconds, counts[0], counts[1] + counts[2]))
            if duration >= args.seconds:
                break
    if duration < args.seconds:
        parser.error(f"Only {duration:.1f}s of complete samples after the selected start")
    frames, real, generated, dxr = totals
    print(f"{duration:.2f}s, {frames} game frames, {real} real and {generated} generated successful presents")
    print(f"Render {frames / duration:.2f} FPS, generated {generated / duration:.2f} FPS, "
          f"total presents {(real + generated) / duration:.2f} FPS")
    rates = [count / seconds for seconds, count, _ in intervals]
    p5 = p95 = rates[0]
    if len(rates) > 1:
        cuts = statistics.quantiles(rates, n=20, method="inclusive")
        p5, p95 = cuts[0], cuts[-1]
    print(f"Render FPS per interval, minimum {min(rates):.2f}, P5 {p5:.2f}, "
          f"median {statistics.median(rates):.2f}, P95 {p95:.2f}")
    if args.target_fps is not None:
        for target, unit, counts in (
            (args.target_fps, "game FPS", ((s, game) for s, game, _ in intervals)),
            (args.target_fps * 2, "successful presents/s", ((s, shown) for s, _, shown in intervals)),
        ):
            below, longest = below_target(counts, target)
            print(f"Intervals below {target:g} {unit} total {below:.2f}s ({100 * below / duration:.1f}%), "
                  f"longest stretch {longest:.2f}s")
    if frames:
        print(f"Generated presents per game frame {generated / frames:.4f}, mean frame time {1000 * duration / frames:.2f} ms")
    print(f"DXR builds recorded {dxr}")
    if len(hud) >= 2:
        cuts = statistics.quantiles(hud, n=20, method="inclusive")
        print(f"Metal HUD sampled {len(hud)} present intervals, P5 {cuts[0]:.2f} ms, "
              f"median {statistics.median(hud):.2f} ms, P95 {cuts[-1]:.2f} ms, "
              f"max {max(hud):.2f} ms, >100ms {sum(ms > 100 for ms in hud)}")
        if args.target_fps is not None and generated:
            period = 1000 / (2 * args.target_fps)
            error = statistics.mean(abs(ms - period) for ms in hud)
            print(f"Metal HUD mean absolute deviation from {period:.2f} ms at "
                  f"{2 * args.target_fps:g} FPS: {error:.2f} ms")
    if hitches is not None:
        print("Hitches " + ", ".join(f">{k[5:]} {n}" for k, n in zip(HITCH_KEYS, hitches)))
    if audio is not None:
        for line in audio_summary(audio, first, previous):
            print(line)
    if queues is not None:
        for line in queue_summary(queues):
            print(line)
    if draws is not None:
        for line in draw_summary(draws, *args.draw_range):
            print(line)
    if not dxr:
        print("No DXR builds in this interval. Check scene selection and RT configuration.")


if __name__ == "__main__":
    try:
        main()
    except GPUFailure as error:
        raise SystemExit(str(error)) from None
