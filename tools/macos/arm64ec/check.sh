#!/bin/sh
# Run the x64 and ARM64EC implementations in one process with synthetic
# data. Keep Wine, the executable and the DLL away from any play profile.
set -eu
cd "$(dirname "$0")/../../.."
app="${VODKA_ARM_WINE:-$PWD/target/macos/MetalSharp-Wine.app}"
export WINE="$app/Contents/MacOS/wine"
export VODKA_GPTK_LIB="${VODKA_COMPARE_GPTK:-$app/Contents/share/metalsharp/runtime/d3dmetal-gptk4-beta4}"
export VODKA_COMPARE_TRANSLATOR=crossarch WINE_4K_PAGES=1 GRAPHICS_BACKEND=d3dmetal
export D3DMETAL_RUNTIME_DIR="$VODKA_GPTK_LIB"
export LARP_MACOS_HOME="$PWD/target/macos/arm64ec/check"
export WINEPREFIX="$LARP_MACOS_HOME/prefix"
. tools/macos/env.sh
target=x86_64-pc-windows-gnullvm
cargo build --locked --target "$target" -p larp-formats --example check_arm64ec
cp target/macos/arm64ec/vodka_arm64ec.dll "$LARP_MACOS_HOME/"
cp "target/$target/debug/examples/check_arm64ec.exe" "$LARP_MACOS_HOME/"
"$WINE" reg.exe add 'HKLM\Software\Microsoft\Wow64\amd64' /ve /t REG_SZ /d libcrossarchitecture.dll /f
exec "$WINE" "$LARP_MACOS_HOME/check_arm64ec.exe"
