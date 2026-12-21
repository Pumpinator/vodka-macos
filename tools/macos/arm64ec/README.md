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

## Experimental native upload recording

The optional renderer DLL adds `vodka_record_uploads_v1`. For batches of
at least 16 uploads, a matching x64 host passes a borrowed command list
and a packet array to ARM64EC once. Native Rust plans the copies and
records them into that list. The host keeps the resources alive, orders
tile waits, submits the list and retires fences. The standard DLL lacks
this export, so it continues to use the x64 recorder.

To build the experiment, use a Rust toolchain with the
`arm64ec-pc-windows-msvc` target, LLVM-MinGW with ARM64EC support and
Windows import libraries. The SDK directory must contain
`crt/lib/arm64ec`, `sdk/lib/um/arm64` and `sdk/lib/ucrt/arm64`.

```sh
VODKA_LLVM_MINGW=/path/to/llvm-mingw \
VODKA_ARM64EC_SDK=/path/to/arm64ec-sdk \
tools/macos/arm64ec/gpu.sh
```

The output is `target/macos/arm64ec/renderer/vodka_arm64ec.dll`.
The build leaves the installed DLL untouched. For a private hardware
check, put the experimental DLL next to a copy of the x64 GPU test
executable in an isolated CrossArch prefix. Run that executable with
`--ignored --exact host::native_upload::native_upload_readback`.
The test checks the bytes read back from the GPU after adjacent and
overlapping writes. A successful readback establishes copy correctness
for these cases. Use separate gameplay runs to measure frame times.

## Experimental ARM64EC executable

The regular launcher still starts an x64 host with an ARM64EC helper DLL.
For a native host build, use the same SDK and toolchain as the upload
experiment, plus Clang with the x86-64 Windows assembler target.

```sh
VODKA_LLVM_MINGW=/path/to/llvm-mingw \
VODKA_ARM64EC_SDK=/path/to/arm64ec-sdk \
tools/macos/arm64ec/host.sh release
```

The executable is `target/arm64ec-pc-windows-msvc/release/vodka.exe`.
Use `dev` for a debug build under `debug/`. Set `VODKA_X64_CLANG` to
select a different Clang binary. Neither build installs the executable.

The loader, renderer, shader translator and audio code compile for ARM64EC.
The title still runs as x64. Calls that depend on its live registers, stack
or return address enter short x64 routines assembled by Clang. The linker
generates the transitions into native Rust. Test-only callers live in
separate archive members. The regular x64 build uses the same assembly
templates directly through Rust.

Run the executable only in a separate CrossArch prefix with a copied save.
The log should identify both the ARM64EC host and the active translator.
The separate batch DLL can still be loaded from beside this executable.
Keep its version fixed when comparing hosts. A shader comparison needs
the same input, device settings and `--pipelines` option on both sides.
Successful pipeline creation alone says nothing about driving frame times.
