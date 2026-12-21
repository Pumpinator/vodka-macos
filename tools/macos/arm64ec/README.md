# Native ARM64EC batches for CrossArch

This DLL runs large texture bands, descriptor layout decoding and
libdeflate zlib streams on ARM64. The x64 executable keeps the game,
command recording and D3DMetal integration. It passes borrowed buffers
directly to the DLL and retains the existing texture walker for partial
blocks, thick layouts, mip tails and small bands. The shader cache format
is unchanged. See the [M5 Pro playtest](../../../README.md#arm64ec-on-crossarch)
for the settings and frame timings from one session. Use the paired runs
below to measure the effect of the DLL on your Mac.

Regular play uses ARM64EC by default. Run `./start-macos.sh --play`
or double-click **Start VODKA.command**. Use `--play --no-arm64ec` to skip
the DLL for one launch. For setup and
a standalone correctness check without launching the game, run

```sh
./start-macos.sh --setup-crossarch
tools/macos/arm64ec/check.sh
```

Setup looks for `arm64ec-w64-mingw32-clang` under `VODKA_LLVM_MINGW/bin`
or on `PATH` before offering to install [LLVM-MinGW](https://github.com/mstorsjo/llvm-mingw/releases/tag/20261202).
The check uses the same MetalSharp app and bundled GPTK as setup.

The check also loads the experimental descriptor exports and verifies
their output, retry mask and handling of invalid addresses. If you have
an older DLL, rebuild it with `tools/macos/arm64ec/build.sh` first.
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
Only the comparison launcher requires the explicit `--arm64ec` flag.
