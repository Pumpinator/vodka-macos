"""Run the real entry points against fake setup and translator scripts."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


@unittest.skipUnless(sys.platform == "darwin", "Apple silicon launcher")
class Start(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name)
        self.root = home/"VODKA checkout"
        tools = self.root/"tools/macos"
        tools.mkdir(parents=True)
        self.env = dict(HOME=str(home), PATH="/usr/bin:/bin:/usr/sbin:/sbin")
        for name in ("Start VODKA.command", "start-macos.sh"):
            shutil.copy2(Path(__file__).resolve().parents[2]/name, self.root/name)
        for name in ("setup.py", "translator.py"):
            (tools/name).write_text("import sys,json; print(json.dumps([%r, *sys.argv[1:]]))" % name)
        self.pref = self.root/".cache/default-runtime"
        self.pref.parent.mkdir()
        self.pref.write_text("crossarch\n")
        self.config = home/".cache/vodka-macos/launcher.json"
        self.config.parent.mkdir(parents=True)
        self.config.write_text("{}")
        self.binary = self.root/"target/x86_64-pc-windows-gnullvm/macdev/vodka.exe"
        self.binary.parent.mkdir(parents=True)
        self.binary.touch(mode=0o755)
        stub = home/".cargo/bin/ps"
        stub.parent.mkdir(parents=True)
        stub.write_text('#!/bin/sh\necho "$FAKE_PROCESS"\n')
        stub.chmod(0o755)
        version = stub.with_name("sw_vers")
        version.write_text('#!/bin/sh\necho "${FAKE_VERSION:-27.2.1}"\n')
        version.chmod(0o755)

    def invoke(self, *args, entry="start-macos.sh", **env):
        return subprocess.run([self.root/entry, *args], cwd=self.root.parent, env={**self.env, **env},
                              text=True, capture_output=True)

    def options(self, *args, **kwargs):
        result = self.invoke(*args, **kwargs)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout.splitlines()[-1])

    def test_finder_and_shell_share_the_full_preset(self):
        expected = ["translator.py", "crossarch", "--thread-qos", "--output", "1080p",
                    "--vsync", "--play", "--prewarm"]
        self.assertEqual(self.options(), expected)
        self.assertEqual(self.options(entry="Start VODKA.command"), expected)
        self.assertEqual(self.options("--play"), expected)
        self.assertEqual(self.options("--play", "--no-vsync"), [a for a in expected if a != "--vsync"])
        self.assertEqual(self.options("--play", "--4k"), expected[:4] + ["4k", "--vsync", "--play"])

    def test_selective_skips_only_full_prewarm_and_keeps_the_launch_guard(self):
        full = self.options("--play")
        self.assertEqual(self.options("--play", "--selective"), full[:-1])
        self.assertEqual(self.options("--play", "--selective", "--fsr4", "off"), full[:-1])
        self.assertEqual(self.invoke("--play", "--selective", FAKE_PROCESS="/a/vodka.exe").returncode, 1)
        self.assertEqual(self.invoke("--play", "--selective", "--4k").returncode, 2)

    def test_auto_selects_crossarch_on_supported_macs_with_arm_wine(self):
        self.pref.unlink()
        self.assertEqual(self.options(), ["setup.py"])
        expected = self.options("--play")
        self.assertEqual(self.options(VODKA_ARM_WINE="/my Wine.app"), expected)
        loader = self.root/"target/macos/MetalSharp-Wine.app/Contents/MacOS/wine"
        loader.parent.mkdir(parents=True)
        loader.touch(mode=0o755)
        self.assertEqual(self.options(), expected)
        self.assertEqual(self.options(entry="Start VODKA.command"), expected)
        self.assertEqual(self.options(FAKE_VERSION="26.5"), ["setup.py"])
        self.assertEqual(self.options("--quick-start"), ["setup.py", "--quick-start"])
        self.pref.write_text("rosetta\n")
        self.assertEqual(self.options(), ["setup.py"])
        self.assertEqual(self.options("--play"), expected)

    def test_first_run_sets_up_missing_configuration_before_play(self):
        self.pref.unlink()
        self.config.unlink()
        loader = self.root/"MetalSharp-Wine.app/Contents/MacOS/wine"
        loader.parent.mkdir(parents=True)
        loader.touch(mode=0o755)
        self.assertEqual(self.options(FAKE_VERSION="26.5"), ["setup.py"])
        result = self.invoke(entry="Start VODKA.command")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("[")]
        self.assertEqual(calls[0], ["setup.py", "--setup-crossarch"])
        self.assertEqual(calls[1][:2], ["translator.py", "crossarch"])

    def test_fsr4_preserves_play_preset_and_source_path(self):
        script = self.root/"tools/macos/translator.py"
        script.write_text("import os,sys,json\nprint(json.dumps([os.environ['VODKA_FSR4'], "
                          "os.environ['VODKA_FSR4_SRC'], *sys.argv[1:]]))")
        self.assertEqual(self.options("--play", "--fsr4", "full-rg", "--fsr4-src", "/a b/source"),
                         ["full-rg", "/a b/source", "crossarch", "--thread-qos", "--output", "1080p",
                          "--vsync", "--play", "--prewarm"])
        self.assertEqual(self.invoke("--play", "--fsr4").returncode, 2)

    def test_explicit_options_and_custom_profiles_keep_their_route(self):
        self.assertEqual(self.options("--setup"), ["setup.py", "--setup"])
        self.assertEqual(self.options("--compare-runtime", "rosetta", "--check"),
                         ["translator.py", "rosetta", "--check"])
        for var in ("VODKA_GAME", "LARP_DATA_DIR", "LARP_MACOS_HOME", "WINE", "VODKA_GPTK_LIB"):
            self.assertEqual(self.options(**{var: "custom"}), ["setup.py"])
        self.pref.unlink()
        self.assertEqual(self.options(), ["setup.py"])

    def test_guard_includes_prewarm_but_allows_inspection(self):
        for process in ("/a/vodka.exe", "vodka.exe prepare-shaders --pipelines",
                        "/bin/Python -B /a/tools/macos/translator.py crossarch --play"):
            result = self.invoke(FAKE_PROCESS=process)
            self.assertEqual(result.returncode, 1)
            self.assertIn("No second launch", result.stderr)
        for mode in ("--check", "--probe"):
            args = self.options("--play", mode, FAKE_PROCESS="/a/vodka.exe")
            self.assertEqual(args[-1], mode)
            self.assertNotIn("--prewarm", args)
            self.assertNotIn("--play", args)
        self.assertEqual(self.invoke("--play", "--unknown").returncode, 2)
