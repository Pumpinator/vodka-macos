# Native ARM64EC batches for CrossArch

This optional DLL runs large texture bands, descriptor layout decoding and
libdeflate zlib streams on ARM64. The x64 executable keeps the game,
command recording and D3DMetal integration. It passes borrowed buffers
directly to the DLL and retains the existing texture walker for partial
blocks, thick layouts, mip tails and small bands. The shader cache format
is unchanged. See the [M5 Pro playtest](../../../README.md#optional-arm64ec-on-crossarch)
for the settings and frame timings from one session. Use the paired runs
below to measure the effect of the DLL on your Mac.

Start with a working CrossArch setup and the current macdev executable.
Use [LLVM-MinGW](https://github.com/mstorsjo/llvm-mingw/releases/tag/20261202)
with `arm64ec-w64-mingw32-clang`. Set `VODKA_LLVM_MINGW` to the installation
directory if the compiler is outside `PATH`. The standalone check uses the
signed MetalSharp Wine app from `VODKA_ARM_WINE` or `target/macos` and the
bundled GPTK 4 beta 4.

```sh
tools/macos/arm64ec/build.sh
tools/macos/arm64ec/check.sh
```

The check exercises both implementations under the same Wine process,
including padded rows, block compression, corrupt streams and descriptor
runs. It uses a dedicated prefix under target and no game data.

To compare with the same executable, settings and original snapshot,
use a fresh pair name and exit fully between launches.

```sh
./start-macos.sh --compare-runtime crossarch --thread-qos --vsync --output 1080p --run ec1
./start-macos.sh --compare-runtime crossarch --thread-qos --vsync --output 1080p --run ec1 --arm64ec
```

The candidate goes in crossarch-ec, with its own Wine prefix, cache,
copy of the save and DLL checksum. Warm both caches equally before
comparing the same route. Check visuals separately. Look for
`ARM64EC enabled` in the candidate log. A missing DLL stops startup.
Omit the flag to use ordinary CrossArch.

For regular play with your active profile's save, use
`./start-macos.sh --compare-runtime crossarch --thread-qos --vsync --output 1080p --play --arm64ec`.
Add `--prewarm` for full preparation.
