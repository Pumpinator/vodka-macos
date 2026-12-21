"""Check private audio driver activation without running Wine or opening a device."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import audio_follow as audio


class AudioFollow(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name) / "private home"
        self.home.mkdir()
        self.driver = self.home / "winevodkaaudio.so"
        self.driver.touch()
        self.probe = self.home / "audio-probe.exe"
        self.probe.touch()
        self.original = dict(VODKA_COMPARE_TRANSLATOR="crossarch", WINEPREFIX=str(self.home / "prefix"))
        self.env = self.original.copy()
        for name, path in (("DRIVER", self.driver), ("PROBE", self.probe), ("OUTPUT", self.home)):
            change = patch.object(audio, name, path)
            change.start()
            self.addCleanup(change.stop)

    @patch("audio_follow.runtime")
    @patch("audio_follow.subprocess.run")
    def test_private_prefix_only_after_verified_activation(self, run, runtime):
        run.return_value = subprocess.CompletedProcess([], 0, stdout=(
            f"{audio.READY}\nVODKA audio probe passed (48000 Hz, 2 channels)\n"))
        audio.enable(self.env, self.home, Path("wine"))
        runtime.assert_called_once()
        arch, signature, launch = run.call_args_list
        self.assertEqual(arch.args[0][1:], ["-verify_arch", "arm64", self.driver])
        self.assertEqual(signature.args[0][1:], ["--verify", "--strict", self.driver])
        self.assertTrue(arch.kwargs["check"] and signature.kwargs["check"])
        self.assertIn("/v Audio /t REG_SZ /d vodkaaudio", launch.args[0][2])
        self.assertEqual(launch.args[0][-1], self.probe)
        self.assertEqual(launch.kwargs["env"]["VODKA_AUDIO_PROBE"], "1")
        self.assertNotIn("VODKA_AUDIO_PROBE", self.env)
        self.assertEqual(self.env["WINEPREFIX"], str(self.home / "prefix-follow-output"))
        self.assertEqual(self.env["LARP_TEST_WINEPREFIX"], self.env["WINEPREFIX"])
        self.assertEqual(self.env["VODKA_AUDIO_DRIVER_ROOT"], str(self.home))

    @patch("audio_follow.runtime")
    @patch("audio_follow.subprocess.run")
    def test_no_fallback_or_partial_activation(self, run, runtime):
        for status, output in [(0, "VODKA audio probe passed"),
                               (0, audio.READY),
                               (0, "vodkaaudio: default render endpoint ready\nVODKA audio probe passed"),
                               (1, f"{audio.READY}\nVODKA audio probe passed")]:
            run.return_value = subprocess.CompletedProcess([], status, stdout=output)
            with self.assertRaisesRegex(ValueError, "did not activate"):
                audio.enable(self.env, self.home, Path("wine"))
            self.assertEqual(self.env, self.original)

    @patch("audio_follow.runtime")
    @patch("audio_follow.subprocess.run")
    def test_refuses_redirected_prefix_before_wine(self, run, runtime):
        (self.home / "prefix-follow-output").symlink_to(self.home / "prefix")
        with self.assertRaisesRegex(ValueError, "symlink"):
            audio.enable(self.env, self.home, Path("wine"))
        self.assertFalse(any(call.args[0][0] == "/bin/sh" for call in run.call_args_list))

    @patch("audio_follow.subprocess.run")
    def test_incompatible_wine_or_missing_driver(self, run):
        with self.assertRaisesRegex(ValueError, "incompatible MetalSharp"):
            audio.enable(self.env, self.home, self.home / "bin/wine")
        self.driver.unlink()
        with self.assertRaisesRegex(ValueError, "needs a local driver"):
            audio.enable(self.env, self.home, Path("wine"))
        run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
