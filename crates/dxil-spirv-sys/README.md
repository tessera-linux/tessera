# dxil-spirv-sys

Hand-written `extern "C"` declarations for the C API of [dxil-spirv](https://github.com/HansKristian-Work/dxil-spirv)
(MIT licensed, `dxil_spirv_c.h`), the 35 functions and the option structs tessera uses. No header text is copied
into this repository. The library is built outside it.

The crate links nothing unless its feature `link` is on, so a workspace without the library still builds and tests.
`tessera-shaders` turns `link` on through its own feature `dxil-spirv` (off by default).

## Build dxil-spirv

Tested with commit `4096eb8d2872922951ec7bf6ceca7a8e74032e19` ("Parse and emit insertvalue.", 2026-11-27, library
version 2.79.0). It contains upstream fix `694cc67`, which the older `e2bb772` lacks; with `e2bb772` two of the
1,667 shaders of `docs/research/02-shader-reuse.md` crash the converter.

```
: "${TESSERA_WORK:?set TESSERA_WORK to the work directory}"
git clone --recursive https://github.com/HansKristian-Work/dxil-spirv "$TESSERA_WORK/tools/dxil-spirv-new"
cd "$TESSERA_WORK/tools/dxil-spirv-new"
git checkout 4096eb8d2872922951ec7bf6ceca7a8e74032e19 && git submodule update --init --recursive
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release -DDXIL_SPV_FUZZ_CLI=OFF -DDXIL_SPV_MISC_CLI=OFF
cmake --build build --target dxil-spirv-c-shared
```

That makes `build/libdxil-spirv-c-shared.so.2.79.0` (5.3 MB; the older build in `tools/dxil-spirv` is RelWithDebInfo
and 74 MB). Source and build directory stay outside the repository.

## Turn it on

```
export DXIL_SPIRV_DIR="$TESSERA_WORK/tools/dxil-spirv-new/build"
cargo test -p tessera-shaders --features dxil-spirv
```

`DXIL_SPIRV_DIR` is the cmake build directory. When it is not set, `build.rs` looks in
`$TESSERA_TOOLS_DIR/dxil-spirv/build`. When the library is not found, the build stops with the commands above.
If the source tree is next to the build directory, `build.rs` also checks the API version in
`dxil_spirv_c.h` (2.79 or newer) and bakes the git commit into `dxil_spirv_sys::COMMIT`, which becomes part of
the SPIR-V cache key.

The directory is added to the rpath of the test, example and bench binaries of `dxil-spirv-sys` and
`tessera-shaders`. A binary of another package that links `tessera-shaders` with the feature on needs the same
rpath (read it from `DEP_DXIL_SPIRV_C_SHARED_DIR` in a build script) or `LD_LIBRARY_PATH`.

## Tests, examples

- `cargo test -p dxil-spirv-sys --features link`: struct sizes against the header, library version.
- `cargo test -p tessera-shaders --features dxil-spirv`: layout, backend, cache and GPU tests (`tests/gpu.rs`
  needs a Vulkan device with `VK_EXT_descriptor_buffer` and `VK_EXT_mutable_descriptor_type`).
- `TESSERA_DXIL_DUMP=<folder of .dxil files>` makes `tests/backend.rs` convert every file in the folder.
- `cargo run --release --features dxil-spirv --example coverage -- <dxil dir> <out dir>` converts a folder and
  writes SPIR-V to `<out dir>` (keep it outside the repository); `--example pipelines -- <dxil dir>` asks the driver
  to create a pipeline from each.
