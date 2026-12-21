"""Build or probe a private CoreAudio driver for MetalSharp Wine v15.

Use trusted Wine source and generated headers. The original CoreAudio source
is https://github.com/metalsharp/MetalSharp-Wine/blob/fd68ac7c0611e34f83c2ede1614b05d448afbb12/dlls/winecoreaudio.drv/coreaudio.c
Only the locally compiled driver is ad hoc signed. Wine, the host audio
settings and the normal game prefix are never modified by this tool.
"""
import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile

import setup

ROOT = setup.ROOT
TOOLS = ROOT / "tools/macos"
OUTPUT = ROOT / "target/macos/audio-follow"
DRIVER = OUTPUT / "aarch64-unix/winevodkaaudio.so"
PROBE = OUTPUT / "audio-probe.exe"
PATCH = TOOLS / "patches/coreaudio-follow-default.patch"
READY = "vodkaaudio: default render endpoint ready, gain and period verified"


def require(path, expected):
    if not path.is_file() or setup.digest(path) != expected:
        raise ValueError(f"Missing or incompatible MetalSharp Wine v15 file: {path}")


def runtime(wine):
    lib = wine.resolve().parent.parent / "lib/wine"
    require(lib / "aarch64-windows/mmdevapi.dll",
            "63c9d503c65f6d6db00676f66b1d59c2da61a22d7324356d97a65fb0a66d9b41")
    return lib / "aarch64-unix"


def verify(driver):
    subprocess.run(["/usr/bin/lipo", "-verify_arch", "arm64", driver], check=True)
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", driver], check=True)


def build(wine, source, headers, coreaudio):
    unix = runtime(wine)
    drv = source / "dlls/winecoreaudio.drv"
    original = coreaudio or drv / "coreaudio.c"
    require(original, "fd62c276003d69653ed2581cfc9219a22c8cd92174869c09a88480c97cbc8645")
    require(drv / "coremidi.c", "4026bd3dfc38900f4e98d24b4834e21cf0abb9010198241c978c9ffe40073994")
    require(drv / "unixlib.h", "272231f2cef86b6255691e5d2e648e459eebbbd242dbb45e97bafd7508a7ab4d")
    require(source / "dlls/mmdevapi/unixlib.h",
            "0de9fde40d091d82afb74df6d01628b87044fc4e0976289af8872919cea2fc21")
    for header in ("config.h", "mmdeviceapi.h", "audioclient.h"):
        if not (headers / "include" / header).is_file():
            raise ValueError(f"Missing generated Wine header {headers}/include/{header}")

    DRIVER.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT) as tmp:
        stage = Path(tmp)
        library, probe = stage / DRIVER.name, stage / PROBE.name
        shutil.copyfile(original, stage / "coreaudio.c")
        subprocess.run(["/usr/bin/patch", "-p3", "-i", PATCH], cwd=stage, check=True)
        subprocess.run(["/usr/bin/clang", "-arch", "arm64", "-dynamiclib", "-O2", "-fPIC",
                        "-fvisibility=hidden", "-fno-strict-aliasing", "-D__WINESRC__", "-DWINE_UNIX_LIB",
                        "-I", drv, "-I", headers / "include", "-I", source / "include",
                        stage / "coreaudio.c", drv / "coremidi.c", unix / "ntdll.so",
                        "-install_name", "@rpath/" + DRIVER.name, "-Wl,-rpath," + str(unix),
                        "-framework", "CoreFoundation", "-framework", "CoreAudio", "-framework", "AudioUnit",
                        "-framework", "AudioToolbox", "-framework", "CoreMIDI", "-o", library], check=True)
        subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none", library], check=True)
        verify(library)
        subprocess.run(["x86_64-w64-mingw32-gcc", "-O2", "-Wall", "-Werror", TOOLS / "audio-probe.c",
                        "-lole32", "-luuid", "-o", probe], check=True)
        probe.replace(PROBE)
        library.replace(DRIVER)
    print(f"Built and verified {DRIVER}. Run python3 tools/macos/audio_follow.py --probe.")


def enable(env, home, wine):
    if env.get("VODKA_COMPARE_TRANSLATOR") != "crossarch" or ":" in str(OUTPUT):
        raise ValueError("Live audio switching requires CrossArch and a checkout path without a colon.")
    if not DRIVER.is_file() or not PROBE.is_file():
        raise ValueError("Live audio switching needs a local driver. Run python3 tools/macos/audio_follow.py --help "
                         "or unset LARP_MACOS_AUDIO_FOLLOW_DEFAULT.")
    runtime(wine)
    verify(DRIVER)
    # Wine stores the backend name persistently. Do not leave the stock
    # prefix pointing at an unavailable driver on the next regular launch.
    prefix = home / "prefix-follow-output"
    if prefix.is_symlink():
        raise ValueError(f"Refusing symlink for private audio prefix {prefix}")
    settings = dict(WINEPREFIX=str(prefix), LARP_TEST_WINEPREFIX=str(prefix),
                    VODKA_AUDIO_DRIVER_ROOT=str(OUTPUT))
    script = r"""
. tools/macos/env.sh
"$WINE" reg.exe add 'HKLM\Software\Microsoft\Wow64\amd64' /ve /t REG_SZ /d libcrossarchitecture.dll /f
"$WINE" reg.exe add 'HKCU\Software\Wine\Drivers' /v Audio /t REG_SZ /d vodkaaudio /f
exec "$WINE" "$1"
"""
    result = subprocess.run(["/bin/sh", "-ec", script, "tools/macos/audio_follow.py", PROBE],
                            cwd=ROOT, env=dict(env, **settings, VODKA_AUDIO_PROBE="1"),
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            encoding="utf-8", errors="replace", timeout=120)
    if (result.returncode or READY not in result.stdout
            or "VODKA audio probe passed" not in result.stdout):
        raise ValueError(f"Private CoreAudio driver did not activate. Rebuild it or unset LARP_MACOS_AUDIO_FOLLOW_DEFAULT "
                         f"for normal playback.\n{result.stdout[-1500:]}")
    env.update(settings)
    print("CrossArch audio verified. Shared playback follows macOS Sound output.", flush=True)


def main():
    import translator
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--build", action="store_true", help="Build only the private driver and x64 WASAPI probe")
    mode.add_argument("--probe", action="store_true", help="Verify backend and default output without playing sound")
    parser.add_argument("--source", type=Path, help="Wine v15 source tree with dlls/ and include/")
    parser.add_argument("--headers", type=Path, help="ARM64 Wine build tree containing generated include/")
    parser.add_argument("--coreaudio", type=Path, help="Optional pristine MetalSharp v15 coreaudio.c")
    args = parser.parse_args()
    if args.build and not (args.source and args.headers):
        parser.error("--build requires --source and --headers")
    wine, lib, _ = translator.resolve_runtime(translator.CROSS, {})
    if args.build:
        build(wine, args.source, args.headers, args.coreaudio)
    else:
        home = OUTPUT / "check"
        enable(translator.settings(home, translator.CROSS, wine, lib), home, wine)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise SystemExit(f"Audio setup failed. {exc}")
