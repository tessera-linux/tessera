# tessera-shim

The Windows shim implements D3D12.X object tables, records command-list calls with
`tessera-proto`, and hands batches to a backend. The Windows build produces an `rlib`
for the vendored VIctory facade and `tessera_shim.dll` for the standalone self-test.
The portable Rust core has Linux tests.

## Build

From the repository root:

```sh
sh tools/build-windows.sh shim
sh tools/build-windows.sh victory
cargo test -p tessera-shim
```

Set `TESSERA_WORK` to an external work directory. The [build helper](../../tools/build-windows.sh)
uses cargo-xwin offline for `x86_64-pc-windows-msvc`. It expects Rust
`1.98.1-x86_64-unknown-linux-gnu` under `$TESSERA_WORK/rustup`, a populated
`$TESSERA_WORK/cargo/registry` and `$TESSERA_WORK/xwin-cache/xwin` containing
`crt`, `sdk` and `DONE`. The helper adds `$TESSERA_WORK/cargo/bin` to `PATH`
and also reads the host Cargo registry if present. The `victory` build links the
shim through the facade and writes `victory.exe` under
`$TESSERA_WORK/target-tessera/x86_64-pc-windows-msvc/diag/`.

## Backends

`device::create_with_backend` accepts an implementation of `Backend`. The
standalone DLL defaults to `NullBackend`, which counts calls and can write
batches to a tessera trace. Under Wine, `TESSERA_BACKEND=native` selects
`UnixLibrary` and `TESSERA_NATIVE_SO` can name the Linux library. The vendored
VIctory facade selects the backend for the title. It defaults to counting calls
and the [live launcher](../../tools/run-tessera-live.sh) selects the native renderer.

The [Wine self-test](tests/wine/README.md) gives the C build and run commands.
The [shim build report](../../docs/research/06-shim-windows-build.md) records the
initial Windows build, descriptor encoding and early replay gaps.
