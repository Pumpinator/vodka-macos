"""Compare x64 VODKA on two Wine hosts or play using a separate Wine prefix."""
import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time

import setup
import host_pressure

ROOT = setup.ROOT
HOME = setup.HOME
PROFILE = "macdev"
BINARY = ROOT / "target/x86_64-pc-windows-gnullvm" / PROFILE / "vodka.exe"
CROSS = "crossarch"
DLL = "libcrossarchitecture.dll"
SETTINGS = dict(D3DM_MTL4="1", D3DM_ENABLE_METALFX="1", D3DM_SUPPORT_DXR="1",
                LARP_RT="hardware", LARP_RT_MISS="faulting", LARP_FRAME_RATE="30",
                LARP_PERF_OVERLAY="1", LARP_DISPLAY_MODE="windowed",
                LARP_RESOLUTION="1280x720", LARP_UPSCALER_SCALE="1.0",
                LARP_FRAME_GENERATOR="dlss", LARP_FRAME_GENERATION="2x",
                LARP_MACOS_INLINE_FG="0", LARP_MACOS_PACING="refresh", LARP_SUBRENDER_WORKERS="5",
                LARP_MACOS_QUICK_START="1", LARP_MACOS_MUTE="1",
                VODKA_VIEW_TREE="0", VODKA_SWITCH_PAD="0", VODKA_SKIP_BUILD="1",
                VODKA_PROFILE=PROFILE, MTL_HUD_ENABLED="0")


def check_slice(binary, arch):
    if not binary.is_file():
        raise ValueError(f"Missing {binary}")
    info = subprocess.run(["/usr/bin/lipo", "-archs", binary], text=True, capture_output=True)
    if info.returncode or not set(arch.split("|")).intersection(info.stdout.split()):
        raise ValueError(f"Need {arch} in {binary} (found {info.stdout.strip() or 'no Mach-O slice'})")


def driver_files(lib, arm):
    unix = lib / "wine" / ("aarch64-unix" if arm else "x86_64-unix")
    return (lib/"external/D3DMetal.framework/Versions/A/D3DMetal",
            lib/"external/libd3dshared.dylib", unix/"d3d12.so", unix/"dxgi.so")


def prepare_driver(lib, translator):
    # GPTK version strings alone miss locally replaced runtime files. A missing
    # or ambiguous adapter must cost a full warm, never a false cache hit.
    try:
        info = subprocess.check_output(
            ["/usr/sbin/system_profiler", "SPDisplaysDataType", "-json"], timeout=8)
        gpu, = json.loads(info)["SPDisplaysDataType"]
        model, cores = gpu["sppci_model"], int(gpu["sppci_cores"])
        if not model.startswith("Apple ") or cores <= 0 or not platform.mac_ver()[0]:
            return None
        identity = [platform.mac_ver()[0], os.uname().version, model, cores, translator]
        arm = translator == CROSS
        windows = lib/"wine"/("aarch64-windows" if arm else "x86_64-windows")
        files = [*driver_files(lib, arm), windows/"d3d12.dll", windows/"dxgi.dll",
                 lib/"external/D3DMetal.framework/Versions/A/Resources/libdxcompiler.dylib"]
        if arm:
            files.extend([lib/"external/CrossArchitecture.framework/CrossArchitecture",
                          lib/"wine/aarch64-unix/libcrossarchitecture.so", lib/"wine/aarch64-windows"/DLL])
        identity.extend(setup.digest(path) for path in files)
        return hashlib.sha256(json.dumps(identity).encode()).hexdigest()
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError):
        return None


def prepare_environment(env, lib, translator):
    warm = env.copy()
    if (os.environ.get("LARP_MACOS_PREPARE_REUSE") == "1"
            and os.environ.get("LARP_PREPARE_FORCE_PIPELINES") != "1"
            and "LARP_EVIDENCE_TELEMETRY" not in os.environ):
        driver = prepare_driver(lib, translator)
        if driver:
            warm.update(LARP_MACOS_PREPARE_REUSE="1", LARP_MACOS_PREPARE_DRIVER=driver)
        else:
            print("Could not identify the Metal driver. Running full prewarm.", flush=True)
    return warm


def validate(translator, wine, lib):
    arm = translator == CROSS
    if arm and int(platform.mac_ver()[0].split(".")[0] or 0) < 27:
        raise ValueError("CrossArch requires macOS 27 or newer")
    loader = next((wine.with_name(name) for name in ("wineloader", "wine-launcher")
                   if wine.with_name(name).is_file()), wine)
    arch = "arm64" if arm else "x86_64"
    check_slice(loader, arch)
    version = setup.metal_version(lib, "aarch64" if arm else "x86_64")
    if not version or re.fullmatch(r"4\.0b0*[0-3]", version):
        raise ValueError("Both arms require the same GPTK 4.0 beta 4 or newer. " + setup.GPTK_LINK)
    for path in driver_files(lib, arm):
        check_slice(path, arch)
    if arm:
        check_slice(lib/"external/CrossArchitecture.framework/CrossArchitecture", "arm64|arm64e")
        check_slice(lib/"wine/aarch64-unix/libcrossarchitecture.so", arch)
        client = lib/"wine/aarch64-windows"/DLL
        if not client.is_file():
            raise ValueError(f"Missing CrossArch client {client}")
    return version


def settings(home, translator, wine, lib):
    # A private home also isolates the lighting cache, NGX aliases and Wine server.
    env = {k: v for k, v in os.environ.items() if not k.startswith(
        ("VODKA_", "WINE", "CX_", "LARP_", "D3DM_", "MTL_", "ROSETTA_"))}
    env.update(SETTINGS, GRAPHICS_BACKEND="d3dmetal", D3DMETAL_RUNTIME_DIR=str(lib))
    if translator == CROSS:
        env["WINE_4K_PAGES"] = "1"
    env.update(LARP_MACOS_HOME=str(home), WINEPREFIX=str(home/"prefix"),
               LARP_TEST_WINEPREFIX=str(home/"prefix"), WINE=str(wine),
               VODKA_GPTK_LIB=str(lib), VODKA_COMPARE_TRANSLATOR=translator)
    return env


def probe(env):
    # Use the exact env.sh Wine loader and prefix that vodka.sh will use.
    # reg.exe is native on ARM64 Wine. Never change the 32-bit x86 translator.
    script = r'''
. tools/macos/env.sh
if [ "$VODKA_COMPARE_TRANSLATOR" = crossarch ]; then
    "$WINE" reg.exe add 'HKLM\Software\Microsoft\Wow64\amd64' /ve /t REG_SZ /d libcrossarchitecture.dll /f
fi
exec "$WINE" "$1"
'''
    with tempfile.TemporaryDirectory(prefix="vodka-translator-") as temp:
        exe = Path(temp) / "probe.exe"
        subprocess.run(["x86_64-w64-mingw32-gcc", "-O2", "-Wall", "-Werror", ROOT/"tools/macos/probe.c",
                        "-o", exe, "-ld3d12", "-ldxgi"], env=env, check=True)
        result = subprocess.run(["/bin/sh", "-ec", script, "tools/macos/translator.py", exe],
                                cwd=ROOT, env=env, stdout=subprocess.PIPE, encoding="utf-8",
                                errors="replace", timeout=120)
    print(result.stdout, flush=True)
    marker = "CPU translator: " + env["VODKA_COMPARE_TRANSLATOR"] + " ("
    if (result.returncode or not any(line.startswith(marker) for line in result.stdout.splitlines())
            or not re.search(r"^4 KiB write watch passed ", result.stdout, re.M)
            or "D3D12 copy, fence and readback passed" not in result.stdout.splitlines()
            or not re.search(r"^DXR tier: [1-9]", result.stdout, re.M)):
        raise ValueError("Translator, write tracking, D3D12 readback or hardware RT check failed. No game launched.")
    return result.stdout


def pair_home(pair, translator, manifest, data):
    # Keep the seed immutable even if gameplay autosaves in the first run.
    pair.parent.mkdir(parents=True, exist_ok=True)
    if not pair.exists():
        if not data.is_dir():
            raise ValueError(f"Missing save directory {data}")
        with tempfile.TemporaryDirectory(dir=pair.parent) as tmp:
            new = Path(tmp)/"pair"
            new.mkdir()
            shutil.copytree(data, new/"seed")
            (new/"manifest.json").write_text(json.dumps(manifest, indent=2))
            new.rename(pair)
    if json.loads((pair/"manifest.json").read_text()) != manifest:
        raise ValueError("Binary, game, GPTK or settings changed. Use a new comparison name.")
    home = pair/translator
    if (home/"data").exists() or (home/"game.log").exists():
        raise ValueError(f"Already recorded {home}. Use a new comparison name.")
    return home


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("translator", choices=("rosetta", CROSS))
    parser.add_argument("--wine", help="Wine root, bin/wine, MetalSharp Wine or CrossOver application")
    parser.add_argument("--gptk", help="GPTK 4 beta 4 redist/lib or containing directory")
    parser.add_argument("--output", choices=tuple(setup.OUTPUT_SIZES), default="720p",
                        help="Series S output size, keeping the internal resolution at 1280x720")
    parser.add_argument("--vsync", action="store_true",
                        help="synchronize presentation and disable tearing instead of refresh pacing")
    parser.add_argument("--thread-qos", action="store_true",
                        help="request MetalSharp Wine's user-initiated thread QoS for both sides of a pair")
    parser.add_argument("--fsr4", choices=setup.FSR4_MODES, help="opt-in FSR 4 hook for --play")
    parser.add_argument("--fsr4-src", help="trusted FSR 4 source directory for --play")
    parser.add_argument("--prewarm", action="store_true",
                        help="with --play, prepare all shaders first and preload all pipelines during startup")
    parser.add_argument("--draw-history", type=Path, metavar="DIR",
                        help="also queue exact pipeline keys from a prior pipelines directory during --play")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="check files only (default)")
    mode.add_argument("--probe", action="store_true", help="test translation and D3D12 without the game")
    mode.add_argument("--run", metavar="PAIR", help="launch one side of a named Series S comparison")
    mode.add_argument("--play", action="store_true",
                      help="play with your regular save, sound and controller in a private Wine prefix")
    args = parser.parse_args(argv)
    if (args.fsr4 or args.fsr4_src) and not args.play:
        parser.error("--fsr4 and --fsr4-src require --play")
    fsr4_env = setup.fsr4_settings(args.fsr4, args.fsr4_src) if args.play else {}
    if args.prewarm and not args.play:
        parser.error("--prewarm requires --play")
    history = None
    if args.draw_history is not None:
        if not args.play:
            parser.error("--draw-history requires --play and cannot affect comparison runs")
        history = args.draw_history.expanduser().resolve()
        if not (history/"drawn-pipelines.txt").is_file():
            parser.error("Choose a pipelines directory containing drawn-pipelines.txt")
    if args.run is not None and not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,63}", args.run):
        parser.error("--run needs a new pair name using letters, numbers, underscores or hyphens")
    saved = json.loads(setup.CONFIG.read_text()) if setup.CONFIG.exists() else {}
    arm = args.translator == CROSS
    name = "MetalSharp-Wine.app" if arm else "MetalSharp-Wine-x86_64.app"
    local = ROOT/"target/macos"/name
    wine_arg = args.wine or (os.getenv("VODKA_ARM_WINE") if arm else None)
    if not wine_arg and local.is_dir():
        wine_arg = local
    if not wine_arg and arm:
        raise ValueError("Supply --wine with a native ARM64 Wine app that supports 4 KiB pages.")
    root = Path(wine_arg or saved.get("wine") or setup.default_wine()).expanduser()
    app_loader = root / "Contents/MacOS/wine"
    wine = setup.wine_path(app_loader.resolve() if app_loader.is_file() else root)
    pe_arch = "aarch64" if arm else "x86_64"
    toolkit = args.gptk or os.getenv("VODKA_COMPARE_GPTK")
    bundled = wine.parent.parent / "share/metalsharp/runtime/d3dmetal-gptk4-beta4"
    if not toolkit and bundled.is_dir():
        toolkit = bundled
    if not toolkit:
        try:
            toolkit = setup.gptk_path(wine.parent.parent, pe_arch)
        except ValueError:
            toolkit = saved.get("gptk")
    if not toolkit:
        raise ValueError("Supply --gptk with GPTK 4 beta 4. " + setup.GPTK_LINK)
    lib = setup.gptk_path(toolkit, pe_arch)
    version = validate(args.translator, wine, lib)
    print(f"Requested {args.translator} with {wine} and D3DMetal {version} from {lib}", flush=True)
    launch = bool(args.run or args.play)
    if not args.probe and not launch:
        print("Files checked. Use --probe to verify the loaded translator without opening the game.")
        return

    base = HOME/"translator-comparison"
    base.mkdir(parents=True, exist_ok=True)
    # Use the same scheduling request on both sides of a comparison. Never
    # inherit WINE_THREAD_QOS or change Wine's regular launcher environment.
    overrides = {"WINE_THREAD_QOS": "1"} if args.thread_qos else {}
    if args.output != "720p":
        overrides.update(LARP_RESOLUTION=setup.OUTPUT_SIZES[args.output],
                         LARP_UPSCALER_SCALE=setup.SERIES_S_SCALES[args.output])
    if args.vsync:
        overrides.update(LARP_VSYNC="1", LARP_NO_TEARING="1")
    if launch:
        if not BINARY.is_file() or not saved.get("game"):
            raise ValueError("Run ./start-macos.sh --setup first to build the shared macdev binary.")
        # Older builds trust VirtualApple alone and can mislabel CrossArch.
        with BINARY.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as binary:
            if binary.find(b"VODKA_COMPARE_TRANSLATOR") < 0:
                raise ValueError("Rebuild with ./start-macos.sh --setup for in-process translator checks.")
            if history and binary.find(b"LARP_MACOS_DRAW_HISTORY") < 0:
                raise ValueError("Rebuild with ./start-macos.sh --setup for draw history support.")
        game = setup.resolve_game(saved["game"], interactive=False)
        fxc = setup.compiler(True)
        manifest = dict(binary=setup.digest(BINARY), game=str(game), game_hash=setup.GAME_HASH,
                        version=version, shared=setup.digest(lib/"external/libd3dshared.dylib"),
                        d3dmetal=setup.digest(lib/"external/D3DMetal.framework/Versions/A/D3DMetal"),
                        fxc=setup.digest(fxc), settings={**SETTINGS, **overrides})
        if args.play:
            home = base/".play"/args.translator
        else:
            pair = base/args.run
            home = pair_home(pair, args.translator, manifest, HOME/"data")
    else:
        home = base/".probes"/args.translator

    home.mkdir(parents=True, exist_ok=True)
    # setup.runtime stages private links without editing the selected application.
    env = settings(home, args.translator, setup.runtime(wine, lib, home=home), lib)
    env.update(overrides)
    if args.thread_qos:
        print("Requesting WINE_THREAD_QOS=1 (requires Wine support)", flush=True)
    evidence = probe(env)
    if not launch:
        return
    # Keep NGX detection markers, compiler DLL, bindings and mods separate from
    # the normal executable. A comparison never loads the user's mods.
    private_bin = home/"bin"
    private_bin.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=private_bin) as temp:
        staged = Path(temp)/"vodka.exe"
        shutil.copy2(BINARY, staged)
        if setup.digest(staged) != manifest["binary"]:
            raise ValueError("Shared build changed during the probe. Retry with the finished build.")
        staged.replace(private_bin/"vodka.exe")
    (private_bin/"nvngx_dlss.dll").touch(exist_ok=True)
    env["VODKA_COMPARE_BIN"] = str(private_bin)
    (home/"probe.txt").write_text(f"{wine}\n{lib}\n{evidence}")
    env["VODKA_FXC"] = str(fxc)
    if args.play:
        env.update(fsr4_env)
        # Forward play controls to both prewarm and the title. Keep probes
        # and paired comparisons isolated from these overrides.
        for key, value in os.environ.items():
            if key.startswith("LARP_DS_") or key in (
                "LARP_EXIT_GAME", "LARP_STREAMED_DISCARD", "LARP_RGB32_RAW", "VODKA_KEEP_AWAKE",
                "LARP_AUDIO_TIMING", "LARP_MACOS_STEREO", "LARP_PIPELINE_WORKERS",
                "LARP_PHOTO_DIR", "LARP_ANISOTROPY", "LARP_BARRIER_PRUNE", "LARP_RAIN_FIX",
                "LARP_MACOS_FAST_WAIT", "LARP_MACOS_STREAMING", "LARP_MACOS_COMPOSITE",
                "LARP_HDR", "LARP_MACOS_HDR_COMPOSITE", "LARP_VIEW_AGE", "LARP_RTAS_COPY_BARRIER",
                "LARP_MACOS_NATIVE_F16", "LARP_MACOS_PAGE_READS",
                "LARP_MACOS_HITCH_REPLAY", "LARP_MACOS_TRACE_REPLAY",
                "LARP_MACOS_AUDIO_STEADY", "LARP_MACOS_FG_COLOR_GUARD", "LARP_METALFX_FG_GUARD",
            ):
                env[key] = value
        # Only explicit play uses normal progress. Wine and caches stay private.
        data = HOME/"data"
        data.mkdir(exist_ok=True)
        env["LARP_DATA_DIR"] = "Z:" + str(data).replace("/", "\\")
        if history:
            env["LARP_MACOS_DRAW_HISTORY"] = "Z:" + str(history).replace("/", "\\")
            print(f"Using read-only pipeline history from {history}", flush=True)
        env.pop("LARP_MACOS_MUTE")
        env.pop("VODKA_SWITCH_PAD")
        print(f"Using your regular save folder {data}", flush=True)
        log = home/f"play-{time.time_ns()}.log"
        if args.prewarm:
            print("Prewarming shaders and pipelines before launch. This can take a long time.", flush=True)
            # The prewarm subcommand includes this prefix's captured shader containers.
            # Run it with the same executable, device, settings and cache as play.
            subprocess.run(["sh", "tools/macos/vodka.sh", "prewarm", str(game.parent)],
                           env=prepare_environment(env, lib, args.translator), cwd=ROOT, check=True)
            env["LARP_LAZY_PIPELINES"] = "0"
            print("Shader preparation finished. Starting with full pipeline preloading.", flush=True)
        else:
            env["LARP_MACOS_OVERLAP_PREWARM"] = "extended"
            env["LARP_MACOS_WARM_REQUEST"] = "Z:" + str(log.with_suffix(".warm")).replace("/", "\\")
    else:
        shutil.copytree(pair/"seed", home/"data")
        log = home/"game.log"
    print(f"Recording {args.translator} to {log}", flush=True)
    monitor = args.play and os.environ.get("VODKA_HOST_PRESSURE") == "1"
    with log.open("xb") as stream, host_pressure.monitor(log, monitor):
        subprocess.run(["sh", "tools/macos/vodka.sh", "run", "--console", "series-s", str(game),
                        "--execute", "--", "-skipToIIS"], env=env, cwd=ROOT, stdout=stream,
                       stderr=subprocess.STDOUT, check=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit(f"VODKA runtime comparison: {exc}")
