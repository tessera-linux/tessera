# tessera

tessera is a Linux graphics research project for an Xbox Series title. A vendored VIctory
loader runs the title's x86-64 code under Wine. A Windows shim records graphics calls in
batches, and a native Linux library in the same process renders them with Vulkan.

## Status (2026-11-30)

**The default live renderer copies title memory.** The experimental shared pool maps
driver-backed pages into title memory and is enabled with `POOL_XMEM=1`. The first live
rendering run on the pool, `livepool1`, drew the world black. The copy path drew parts of
gameplay. In the 1080p-output `live36` sample, matched gameplay took 196–198 ms per present,
about five presents a second. See the [run notes](docs/STATE.md) and
[memory-model decision record](docs/decisions.md#d16-the-memory-model-r4-proposed-open-for-the-user-2026-11-30).

The goal is 30 frames a second in play. This is a research log with no playable build.
Measurements in the notes are from an RX 6800 with Mesa RADV, a Ryzen 5 5600X and Wine.
Game files and captured title data stay outside the repository under the [asset policy](docs/policy.md).

## Build

**Linux crates.** Use system Rust. The workspace declares Rust 1.88 as its minimum.
The default members build with the command below. Some tests use a Vulkan device, so
start with the CPU-only packages under [First steps](#first-steps).

```sh
cargo build --locked
```

**Windows shim and launcher.** Set `TESSERA_WORK` to an external work directory.
The Windows helper uses cargo-xwin with the `x86_64-pc-windows-msvc` target and expects
a prepared Rust toolchain, Cargo registry and xwin cache for its offline build.
See the [shim README](crates/tessera-shim/README.md) for the layout.

```sh
sh tools/build-windows.sh shim
sh tools/build-windows.sh victory
```

**Native Linux library for live rendering.** Build the external converter using the
[dxil-spirv instructions](crates/dxil-spirv-sys/README.md). The helper builds
`tessera-native` with rendering and window support and puts it beside the converter
library under `$TESSERA_WORK/tessera-native/`. Set `DXIL_SPIRV_DIR` if your converter
build is outside `$TESSERA_WORK/tools/dxil-spirv-new/build`.

```sh
sh tools/build-native.sh
```

## First steps

**Without game files.** Run the format and trace tool tests, write a synthetic triangle
trace, validate it, and walk it with the CPU-only replay checker.

```sh
cargo test --locked -p tessera-proto -p tessera-trace
trace_dir=$(mktemp -d)
cargo run --locked -p tessera-trace -- synth --scene triangle "$trace_dir/triangle.tess"
cargo run --locked -p tessera-trace -- check "$trace_dir/triangle.tess"
TESSERA_DRY=1 cargo run --locked -p tessera-replay -- "$trace_dir/triangle.tess"
```

The dry replay of the synthetic scene prints findings; "shader did not translate" is expected because
the synthetic shaders are placeholders. It makes no Vulkan device.

The standalone [memory export](experiments/memory-export/README.md) and
[sparse buffer](experiments/sparse-mirror/README.md) experiments have their own
build and run instructions and use Vulkan without a title.

**With your own copy of the title.** Set `TITLE_DIR` to the absolute Linux path to
the title files and `TITLE_EXE` to the executable's path or its name inside that directory.
Set `TESSERA_WORK` to an absolute external path for builds, the Wine prefix, caches and logs.
The launchers expect Wine at `$TESSERA_WORK/target-remap/bin/wine` and use
`$TESSERA_WORK/prefix` unless you set `WINEPREFIX`. The notes used a patched Wine 11.20
build that is not included. See the [Wine notes](docs/knowledge/03-wine-and-driver-facts.md).

Build the Windows launcher for both modes and the native library for live rendering.
`DATA` names a data folder under `TESSERA_WORK` and defaults to `data-tessera-save`.
The recorded runs used a local save copy in that folder. Choose one launcher from the
repository root. The boot launcher counts graphics calls. The live launcher draws
and stops submitting GPU work after 600 presents by default.

```sh
sh tools/run-tessera-boot.sh
sh tools/run-tessera-live.sh
```

## Reading the notes

- [Index of every document](docs/index.md) — the map: what is where, and what is not in this tree
- [Current status](docs/STATE.md), [progress](docs/PROGRESS.md) and [glossary](docs/glossary.md)
- [Architecture](docs/architecture.md), [decisions](docs/decisions.md) and [roadmap](docs/roadmap.md)
- [Prior measurements](docs/knowledge/), [research notes](docs/research/) and [vendor provenance](vendor/README.md)

Some commands in the notes record runs that used external logs, data or scripts absent
from this repository. In those notes, `<work>` is `TESSERA_WORK`, `<clones>` is a directory
of reference forks, and `<title-dir>` is `TITLE_DIR`.

## Licence

GPL-3.0-or-later.
