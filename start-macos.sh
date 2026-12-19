#!/bin/sh
set -eu
root="$(cd "$(dirname "$0")" && pwd -P)"
export PATH="$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:$PATH"
if [ "$(uname -s)" != Darwin ] || [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" != 1 ]; then
    echo "This launcher requires an Apple silicon Mac." >&2
    exit 1
fi
# Finder and the bare command share the preset. Keep explicit paths and
# custom save profiles on the setup launcher, which handles those overrides.
if [ "$#" -eq 0 ] && [ -z "${LARP_MACOS_HOME:-}${LARP_DATA_DIR:-}${VODKA_GAME:-}${WINE:-}${VODKA_GPTK_LIB:-}" ]; then
    preference="$root/.cache/default-runtime"
    if [ -f "$preference" ]; then
        if grep -qx crossarch "$preference"; then set -- --play; fi
    elif [ -n "${VODKA_ARM_WINE:-}" ] || [ -x "$root/target/macos/MetalSharp-Wine.app/Contents/MacOS/wine" ]; then
        version="$(sw_vers -productVersion)"
        if [ "${version%%.*}" -ge 27 ]; then set -- --play; fi
    fi
fi
if [ "${1:-}" = --play ]; then
    shift
    cd "$root"
    if [ -e .git ] && [ "$(git branch --show-current)" != main ]; then
        echo "Switch to main before launching the CrossArch play preset." >&2
        exit 1
    fi
    output=1080p
    sync=--vsync
    mode=--play
    fps=
    borderless=
    option=
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --fsr4|--fsr4-src)
                [ "$#" -ge 2 ] || { echo "Missing value for $1" >&2; exit 2; }
                if [ "$1" = --fsr4 ]; then export VODKA_FSR4="$2"; else export VODKA_FSR4_SRC="$2"; fi
                shift 2
                continue ;;
            --fps)
                [ "$#" -ge 2 ] || { echo "Missing value for $1" >&2; exit 2; }
                case "$2" in
                    20|30|40|60) fps=$2 ;;
                    *) echo "Use --fps 20, 30, 40 or 60" >&2; exit 2 ;;
                esac
                shift 2
                continue ;;
            --borderless)
                borderless=--borderless
                shift
                continue ;;
        esac
        if [ -n "$option" ]; then echo "Specify only one play option." >&2; exit 2; fi
        option=$1
        case "$option" in
            --4k) output=4k ;;
            --selective) : ;;
            --no-vsync) sync= ;;
            --check|--probe) mode="$option" ;;
            *) echo 'Use --play [--4k | --selective | --no-vsync | --borderless | --fps N | --check | --probe] [--fsr4 MODE --fsr4-src PATH]' >&2; exit 2 ;;
        esac
        shift
    done
    set -- --compare-runtime crossarch --thread-qos --output "$output" ${sync:+"$sync"} "$mode"
    if [ "$mode" = --play ]; then
        if ps -axo comm= | grep -qiE '(^|[/\\])vodka\.exe$' ||
           ps -axww -o args= | grep -qiE '(^|[/\\ ])vodka[.]exe[[:space:]]+(run|prepare-shaders)([[:space:]]|$)|^[^ ]*[Pp]ython[^ ]* .*tools/macos/translator[.]py .*--play'; then
            echo "VODKA is already starting or open. No second launch." >&2
            exit 1
        fi
        if [ ! -x target/x86_64-pc-windows-gnullvm/macdev/vodka.exe ] ||
           [ ! -f "${LARP_MACOS_HOME:-$HOME/.cache/vodka-macos}/launcher.json" ]; then
            ./start-macos.sh --setup
        fi
        if [ -n "$fps" ]; then set -- "$@" --fps "$fps"; fi
        if [ -n "$borderless" ]; then set -- "$@" --borderless; fi
        history="${LARP_MACOS_HOME:-$HOME/.cache/vodka-macos}/cache/d3dmetal-4.0b3/pipelines"
        if [ "$output" = 1080p ]; then
            if [ "$option" != --selective ]; then set -- "$@" --prewarm; fi
        elif [ -f "$history/drawn-pipelines.txt" ]; then
            set -- "$@" --draw-history "$history"
        fi
    fi
    echo "Series S • CrossArch • Metal 4 • 720p to $output"
fi
if [ "${1:-}" = --compare-runtime ]; then
    shift
    exec /usr/bin/python3 -B "$root/tools/macos/translator.py" "$@"
fi
if ! xcode-select -p >/dev/null 2>&1 || ! xcrun --find clang >/dev/null 2>&1; then
    echo "Install Apple's Command Line Tools with xcode-select --install and run this again." >&2
    if [ "${1:-}" != --check ] && [ -t 0 ]; then
        printf 'Open the Apple installer now? [y/N] '
        read -r ok
        case "$ok" in y|Y|yes) xcode-select --install ;; esac
    fi
    exit 1
fi
exec /usr/bin/python3 "$root/tools/macos/setup.py" "$@"
