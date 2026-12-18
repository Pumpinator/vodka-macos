"""Check the boundary between submitted frames and a failed GPU queue."""
import datetime as dt
import unittest

import rates


class Samples(unittest.TestCase):
    start = dt.datetime.fromisoformat("2026-01-01T00:00:00+00:00")
    row = ("2026-01-01T00:00:01Z INFO macOS frame rates frames=30 seconds=1.0 "
           "real=30 generated=29 dxr_builds_recorded=123")
    fault = "[ERROR] ExecuteCL MTL4 completion error: Error Domain=MTL4CommandQueueErrorDomain"
    banner = "2026-01-01T00:00:00Z INFO vodka: host: Wine 11.0"

    def test_terminal_styling_preserves_frame_counts_and_gpu_faults(self):
        styled = "\x1b[2m" + self.row.replace("Z ", "Z\x1b[0m ").replace("=", "\x1b[0m\x1b[2m=\x1b[0m")
        self.assertEqual(list(rates.samples([styled], self.start)), list(rates.samples([self.row], self.start)))
        with self.assertRaises(rates.GPUFailure):
            list(rates.samples([self.fault.replace("completion", "\x1b[31mcompletion\x1b[0m"), styled], self.start))

    def test_draw_range_keeps_whole_window_and_weights_inclusive_bounds_by_time(self):
        rows = []
        lines = [self.row.replace("01Z", "00Z") + " draws_per_frame=5000"]
        for end, duration, draws in [(1, 1, 4000), (2, 1, 2500), (4, 2, 8100), (6, 2, 8000), (7, 1, 3900)]:
            line = self.row.replace("01Z", f"{end:02d}Z").replace("seconds=1.0", f"seconds={duration}")
            lines.append(line + f" draws_per_frame={draws}")
        self.assertEqual(len(list(rates.samples(lines, self.start, draws=rows))), 5)
        self.assertEqual(rates.draw_summary(rows, 4000, 8000), [
            "Intervals averaging 4000-8000 draws/frame covered 3.00s (42.9%), below 2.00s, above 2.00s",
            "Longest stretch outside draw range 3.00s",
            "In range only, 20.00 native FPS, 39.33 successful presents/s",
        ])

    def test_draw_range_does_not_invent_missing_counts_or_rates(self):
        rows = []
        list(rates.samples([self.row + " draws_per_frame=2500"], self.start, draws=rows))
        result = rates.draw_summary(rows, 4000, 8000)
        self.assertIn("0.00s (0.0%)", result[0])
        self.assertEqual(len(result), 2)
        list(rates.samples([self.row], self.start, draws=rows))
        self.assertEqual(rates.draw_summary(rows, 4000, 8000), ["Draw counts unavailable for the full interval"])

    def test_queues_count_only_complete_intervals_and_weight_by_game_frames(self):
        a = self.row + (" queues_empty_avg_ms=2 empty_while_submitting_avg_ms=1"
                        " submit_gpu_wait_avg_ms=9")
        b = self.row.replace("01Z", "02Z").replace("frames=30", "frames=10") + (
            " queues_empty_avg_ms=18 empty_while_submitting_avg_ms=3 submit_gpu_wait_avg_ms=1")
        rows = []
        list(rates.samples([self.row.replace("01Z", "00Z"), a, b], self.start, queues=rows))
        self.assertEqual(rates.queue_summary(rows), [
            "Both host queues empty 6.00 ms/game frame",
            "  Of that, submitter working 1.50 ms/game frame",
            "Submitter waiting for GPU 7.00 ms/game frame (separate counter)",
        ])

    def test_queues_do_not_invent_missing_measurements(self):
        old = (20, {"queues_empty_avg_ms": "5.1"})
        self.assertEqual(rates.queue_summary([old]), ["Both host queues empty 5.10 ms/game frame"])
        for rows in ([], [old, (1, {})], [(0, old[1])]):
            self.assertEqual(rates.queue_summary(rows), ["Queue timing unavailable for the full interval"])
        rows = []
        failed = ["WARN card's clock: no thread", self.row + " queues_empty_avg_ms=0"]
        self.assertEqual(len(list(rates.samples(failed, self.start, queues=rows))), 1)
        self.assertEqual(rates.queue_summary(rows), ["Queue timing unavailable for the full interval"])

    def test_hud_uses_interval_column_and_skips_crossing_batch(self):
        def batch(n):
            return f"2026-01-01 09:00:02.331 wineloader[1:2] metal-HUD: {n},123,456,8.33,29.6,25.01,0.04"

        lines = [batch(1), self.row, batch(3), batch(5), batch(3), batch(5), batch(9),
                 self.row.replace("00:01Z", "00:02Z"), batch(11)]
        hud = []
        rows = rates.samples(lines, self.start, hud)
        next(rows)
        next(rows)
        self.assertEqual(hud, [8.33, 25.01] * 2)

    def test_hud_ignores_incomplete_and_invalid_pairs(self):
        self.assertEqual(rates.hud_batch("metal-HUD: 101,100,200,16.67,0.00"), (101, [16.67]))
        self.assertEqual(rates.hud_batch("metal-HUD: 103,100,200,2204.09,0.00"), (103, [2204.09]))
        for values in ("", "1,2,3", "1,2,3,5", "1,2,3,4,5,6", "1,2,3,0,1",
                       "1,2,3,nan,5", "1,2,3,4,inf", "1,2,3,4,5oops", "x,2,3,4,5"):
            with self.subTest(values=values):
                self.assertIsNone(rates.hud_batch("metal-HUD: " + values))

    def test_below_target_weights_seconds_and_breaks_at_exact_target(self):
        intervals = [(1, 29), (1.5, 44), (1, 30), (1, 31), (2, 57)]
        self.assertEqual(rates.below_target(intervals, 30), (4.5, 2.5))
        self.assertEqual(rates.below_target(intervals, 25), (0, 0))

    def test_game_rate_can_hold_while_generation_falls_short(self):
        _, seconds, (frames, real, generated, _), _ = next(rates.samples([self.row], self.start))
        self.assertEqual(rates.below_target([(seconds, frames)], 30), (0, 0))
        self.assertEqual(rates.below_target([(seconds, real + generated)], 60), (1, 1))

    def test_startup_uses_first_success_and_skips_unobserved_milestones(self):
        lines = ["launcher output", self.banner,
                 "2026-01-01T00:00:16Z INFO macOS quick start: confirming Player A once",
                 "2026-01-01T00:00:39Z INFO MetalFX 2x interpolator created",
                 "2026-01-01T00:00:39.5Z INFO macOS frame interpolation succeeded",
                 self.fault]
        self.assertEqual(list(rates.startup(lines)), [
            (16, "Player A auto-confirmed"), (39.5, "First successful interpolation")])

    def test_macos_upscaler_and_legacy_marker(self):
        for name in ("DLSS", "MetalFX", "FSR 4"):
            line = f"2026-01-01T00:00:38Z INFO {name}: first frame evaluated"
            self.assertEqual(list(rates.startup([self.banner, line])), [(38, "First upscaler evaluation")])

    def test_only_measure_camera_lock_spanning_first_interpolation(self):
        look = "Z INFO LookInputBlock camera-look lock state changed locked="
        lock = "2026-01-01T00:00:25" + look + "true"
        unlock = "2026-01-01T00:00:26" + look + "false"
        pair = "2026-01-01T00:00:39Z INFO macOS frame interpolation succeeded"
        early = [self.banner, lock, unlock]
        loading = early + [lock.replace(":25Z", ":36Z"), pair]
        after = unlock.replace(":26Z", ":47Z")
        seen = [(39, "First successful interpolation")]
        self.assertEqual(list(rates.startup(early + [pair, after])), seen)
        self.assertEqual(list(rates.startup(loading)), seen)
        self.assertEqual(list(rates.startup(loading + [after, self.fault])),
                         seen + [(47, "Camera look unlocked after interpolation")])
        self.assertEqual(list(rates.startup(loading + [after.replace("00:00:47", "00:02:47")])), seen)
        with self.assertRaises(rates.GPUFailure):
            list(rates.startup(loading + [self.fault, after]))

    def test_storage_windows_stop_at_first_interpolation(self):
        batch = ("Z DEBUG dstorage requests, last 5.1 s: 12345 "
                 "(400.5 MB of destination; file sources 12344, memory 1), failed 2; by kind: plain")
        lines = [self.banner, "2026-01-01T00:00:08" + batch,
                 "2026-01-01T00:00:13" + batch.split(", failed")[0],
                 "2026-01-01T00:00:14Z INFO LookInputBlock camera-look lock state changed locked=true",
                 "2026-01-01T00:00:15Z INFO macOS frame interpolation succeeded",
                 "2026-01-01T00:00:18" + batch]
        self.assertEqual(list(rates.startup(lines)), [
            (8, "DirectStorage last 5.1s: 12,345 requests, 400.5 MB destination, 2 failed"),
            (15, "First successful interpolation")])

    def test_incomplete_startup_never_infers_gameplay(self):
        ready = "2026-01-01T00:00:26Z INFO render phases are built ms=2964"
        self.assertEqual(list(rates.startup([self.banner, ready, ready])),
                         [(26, "Render phases ready (includes 2.96s pipeline hold)")])
        for lines in ([ready], [self.banner, self.banner], [self.banner, self.fault, ready]):
            with self.assertRaises(ValueError):
                list(rates.startup(lines))

    def test_streaming_predictions_are_separate_from_pipeline_hold(self):
        hold = "2026-01-01T00:00:22Z INFO render phases are built predicted=432 ms=1200"
        tail = ("2026-01-01T00:00:28Z INFO pipelines: quick start predictions queued "
                "during streaming admitted=1102 ms=6000")
        self.assertEqual(list(rates.startup([self.banner, hold, tail, tail])), [
            (22, "Render phases ready (includes 1.20s pipeline hold)"),
            (28, "Streaming prewarm stopped (1,102 predictions queued)")])
        self.assertEqual(list(rates.startup([self.banner, tail + " replayed=67"])), [
            (28, "Streaming prewarm stopped (1,102 jobs queued, including 67 recovered)")])
        self.assertEqual(list(rates.startup([self.banner, tail + " replayed=0"])),
                         list(rates.startup([self.banner, tail])))

    def test_fault_invalidates_later_successful_presents(self):
        for fault in (self.fault, "Metal progress probe: repeated stale GPU writes",
                      "kIOGPUCommandBufferCallbackErrorHang", "larp: host GPU failure: fence"):
            with self.subTest(fault=fault), self.assertRaises(rates.GPUFailure):
                list(rates.samples([fault, self.row], self.start))

    def test_clean_interval_before_fault_remains_measurable(self):
        stream = rates.samples([self.row, self.fault, self.row], self.start)
        self.assertEqual(next(stream)[2], [30, 30, 29, 123])
        with self.assertRaises(rates.GPUFailure):
            next(stream)

    def test_audio_uses_only_complete_report_intervals_and_hitch_end_times(self):
        def report(second):
            return (f"2026-01-01T00:00:{second:02d}Z INFO audio timing opus=20 opus_max_us=6500 "
                    "opus_over_block=1 opus_failed=0 dsp=3 dsp_max_us=42 dsp_over_block=0 dsp_failed=0 "
                    "dsp_overlap=2 xma_reads=11 xma_empty=4 xma_bad=0 xma_pass_us=1123 xma_rest_us=3031")
        hitch = "Z WARN hitch: frame interval exceeded threshold dt_ms="
        lines = [report(1), report(6), "2026-01-01T00:00:07" + hitch + "100.0",
                 "2026-01-01T00:00:08" + hitch + "139.2", report(11) + " xma_peak=32767",
                 "2026-01-01T00:00:15Z INFO audio timing opus=20", report(20)]
        rows = list(rates.audio_summary(lines, self.start + dt.timedelta(seconds=2),
                                        self.start + dt.timedelta(seconds=16)))
        self.assertEqual(len(rows), 1)
        self.assertIn("00:00:11+00:00 (5.00s)", rows[0])
        self.assertIn("Opus >5.33ms 1/20", rows[0])
        self.assertIn("overlaps 2, XMA empty 4/11 bad 0 peak 32767", rows[0])
        older = list(rates.audio_summary([report(1), report(6)], self.start, self.start + dt.timedelta(seconds=10)))
        self.assertIn("peak n/a", older[0])
        self.assertIn("frames >100ms 1", rows[0])

    def test_audio_output_only_matches_a_frame_spanning_the_event(self):
        prefix = "2026-01-01T00:00:"
        success = "Z INFO larp_hle::spatial_fallback: audio: the title set up its spatial output"
        lines = [prefix + "02" + success, prefix + "04" + success,
                 prefix + "05Z WARN hitch: frame interval exceeded threshold dt_ms=1893.6",
                 prefix + "06Z WARN larp_hle::spatial_fallback: audio: could not initialize"]
        rows = list(rates.audio_summary(lines, self.start, self.start + dt.timedelta(seconds=10)))
        self.assertEqual(len(rows), 3)
        self.assertIn("No complete audio intervals", rows[0])
        self.assertNotIn("during", rows[1])
        self.assertIn("during a 1893.6ms frame", rows[2])

    def test_missing_hitch_counts_are_distinct_from_zero(self):
        counts = " over_100ms=3 over_250ms=2 over_500ms=1 over_1s=0"
        self.assertIsNone(next(rates.samples([self.row], self.start))[3])
        self.assertEqual(next(rates.samples([self.row + counts], self.start))[3], [3, 2, 1, 0])


if __name__ == "__main__":
    unittest.main()
