# 16. The vendored VIctory HLE with a facade (step 1 of research/15), 2026-11-28

Labels: **measured** (a command that was run, named), **read** (file:line), **guess**.

## What was copied

The loader and console APIs come from public VIctory forks. [vendor/README.md](../../vendor/README.md)
gives the measured provenance (2026-11-30): of 134 files with an upstream path, 105 are
byte-identical to blobs in the history of Marvisak/VIctory, fxceless/victory-fork, SlaktarnVI or
lobomfz/VIctory-xmem (xmem's first commit `3d997853cd9cfa274695a97000ea35629df1213a` alone matches 90),
7 differ only by publication edits, 11 carry local changes (the translator stack guard, the
`host.rs` serializer edit, inlined `Cargo.toml` keys, `xmem.rs`, `crash.rs`), and 11 have a base only in a
Belobug/VIctory-Belobug-AMD clone whose GitHub URL returned 404. `bcpack-tables.bin` is identical to
`origin/HEAD` of all four public repositories; `xg.rs` and `sgd5.rs` to fxceless/victory-fork and
SlaktarnVI (`368967f8fea2a982cea134c5a051b2afe7d9fc8f`, `88abc53a67012786f9d998d6539dbf0a4597e386`).
The Whiplash source drop is public; it is a reference, and 42 vendored files equal its `Whiplash-NVIDIA` tree.

The following inventory and diff results describe the initial integration on
2026-11-28 against `OLD`, the source tree used for that copy.

| Directory in `vendor/` | From OLD | Files | Bytes | `.rs` lines |
|---|---|---|---|---|
| `victory-core` | `crates/victory-core` | 5 | 16,080 | 456 |
| `victory-pe` | `crates/victory-pe` | 5 | 57,419 | 1,635 |
| `victory-pipeline` | `crates/victory-pipeline` | 3 | 9,093 | 259 |
| `victory-game` | `crates/victory-game` | 3 | 9,699 | 243 |
| `victory-loader` | `crates/victory-loader` | 20 | 277,595 | 6,401 |
| `victory-hle` | `crates/victory-hle` | 36 | 828,132 | 23,268 |
| `victory-app` (package name `victory`) | `apps/victory` | 13 | 147,724 | 3,873 |
| `victory-gpu-facade` (package name `victory-gpu`) | new, tessera's | 14 | 17,645 | 441 |

(`find vendor/<dir> -type f`, `wc -c`, `wc -l`.) Every copied file is `.rs` or `Cargo.toml`
(`find vendor -type f | sed 's/.*\.//' | sort | uniq -c`: 136 rs, 10 toml, 1 md, 1 bin; the `.bin` is the
existing BCPack table, the `.md` is `vendor/README.md`). No target dirs, caches, logs, `.cache` files or
binaries were in the source directories and none were copied. `sh tools/policy-check.sh` prints
`policy: clean` with no change to its allow-list.

`vendor/victory-shader` and `vendor/victory-formats` were reused. Measured with `diff -rq` against OLD: the
`src/` of both are identical to OLD's; the `Cargo.toml` files differ only as `vendor/README.md` says
(workspace keys inlined); `victory-formats` lacks OLD's `examples/` directory. The HLE needs
`victory-formats` only (hle `Cargo.toml`); the app needs `victory-shader` with feature `host`.

Because the vendored `Cargo.toml` files still say `x.workspace = true`, the root `Cargo.toml` gained the
workspace dependencies they name (versions as OLD's root `Cargo.toml`), the internal path entries, and
`[profile.diag]` (`inherits = "release"`, `debug = "line-tables-only"`, as OLD). `Cargo.lock` grew by 539 lines
(`git diff --stat`); the crates resolved offline from the local registry.

## Vendored lines changed

Measured with `diff -r` against OLD:

- At the time of the copy, `victory-core`, `victory-pe`, `victory-pipeline`, `victory-game`,
  `victory-loader`, `victory-hle` and `apps/victory` matched `OLD` byte for byte. The
  facade made the plan's two edits (`xmem.rs`, `d3d12x.rs:14-26`) unnecessary for this step: the facade's
  `device::create` is a safe `extern "system"` function, so `d3d12x.rs` compiles as it is; and `xmem.rs`
  keeps its own sections (see "Memory model").
- `vendor/victory-shader/src/emit/host.rs`: 2 lines removed, 36 added (an extra `serialize_versioned`
  function after the `use` lines, and one call site at line 386 now calls it). Reason, measured: the first link
  of `victory.exe` stopped with `lld-link: error: D3D12SerializeVersionedRootSignature was replaced`. The
  `windows` crate (used by this file under feature `host`) imports that name from `d3d12.dll`, and
  `tessera-shim` exports a `#[no_mangle]` function of the same name in the same object file as code the
  device needs (`llvm-nm` on the shim rlib: `cgu.05` holds the three root exports and `pipelines::graphics`).
  `-C link-arg=/FORCE:MULTIPLE` did not help (measured: same error). The new function looks the export up in
  `d3d12.dll` at run time, as the shim does. `tessera-shaders` also uses this crate; on Linux the file is
  `cfg(windows)`, so nothing changes there. Remove it when the shim can switch its exports off (below).
- `vendor/victory-shader/Cargo.toml`, `victory-formats/Cargo.toml`: not touched by this step.

## The facade (`vendor/victory-gpu-facade`, package `victory-gpu`)

Depends on `tessera-shim` (rlib), `tessera-proto`, `tracing`; `windows-sys` on Windows. It has a
`diagnostics` feature that does nothing, so the HLE's `victory-gpu/diagnostics` line resolves.

The six D3D12.X exports are the shim's. The names the HLE uses, found by compiling (the build stops at the
first missing name; the list in research/03 section 1.2 was close, and `timeline::Span::end` and
`pipeline::known::*` (used by `apps/victory/src/warm.rs`) were not in it):

| Path in the facade | What VIctory's original did | The facade | Why that is safe for a boot with a null renderer |
|---|---|---|---|
| `device::{create, configure_virtual_memory, IID}` | its own host-D3D12 device | `configure_virtual_memory`, `IID`: re-exported from the shim. `create`: sets the logger and the console memory sizes once, then `create_with_backend` with `CountingBackend` | the shim's device is what the title needs. |
| `object::{HRESULT, Iid, Object}`, `root::{serialize, serialize_versioned, create_deserializer}` | same | re-exported from the shim | -- |
| `resource::{use_allocator, use_page_mapper, use_many_page_mapper}` and the four type names | stored; used by resource memory and the queue's `CopyPageMappingsBatchX` | forwarded to `tessera_shim::hooks`, which has the same three functions (read: `crates/tessera-shim/src/hooks.rs:30-45`; queue use at `queue.rs:472`) | the shim applies page mappings itself, so the facade does not. |
| `on_failure`, `on_wine`, `console::*` | host failure reporter; Wine check; console model | `on_failure` forwarded to `hooks::on_failure`; `on_wine` and `console.rs` are VIctory's code | -- |
| `frames_begun` | the frame clock's count | presents counted by `CountingBackend` | log only (`run.rs:336`). `// shortcut:` it counts presents, not waits that ended. |
| `kernel_writing(at,len) -> KernelWrite`, `kernel_will_write` | opened guarded (read-only) blocks under the range, kept refresh from re-guarding until the guard dropped (`watch.rs:3915,3942`) | unit guard, no-op | **This is the stub plan hazard 2 is about.** The guard layer made pages read-only so a kernel write (`ReadFile`, `fread`, DirectStorage) failed short and the title retried; `kernel_writing` existed to open them first (comment `watch.rs:3942-3949`). With no shadow nothing is made read-only, so `ReadFile` into title memory is a plain call. The HLE reads no value from either: `files.rs:538,573` bind and drop the guard, `dstorage.rs:1603-1614` ignore it. |
| `title_memory_written(at,len,pages)` | opened guarded blocks, marked textures due (`watch.rs:4021`) | no-op | return is `()`; only reaches guarded host copies. |
| `title_memory_{allocated,freed,placeholder,replacing_placeholder,remapped,unmapping,splitting}`, `title_view_shown`, `title_memory_{section,section_gone,view}` | fed the shadow, the watch and the in-place heaps (`watch.rs:1954-4361`, `inplace.rs:313-340`) | no-ops | all return `()` (read at every call in `xmem.rs`); xmem's own `PAGES`, `Physical.views`, `SHOWN` are separate state in `xmem.rs` and still work. |
| `title_memory_remapping() -> Remapping`, `title_memory_reading() -> Reading` | the write and read half of one RwLock: a mapping change excluded in-place readers (`watch.rs:4268,4292`) | unit guards, no lock | the only in-place reader was the GPU copy. One reader remains, a test (`xmem.rs:2280`), not part of a boot. |
| `probe_mapping(call) -> ProbeSpan` | timed a mapping call for `VICTORY_PROBE` | empty span | diagnostics. |
| `timeline::{span, Span::{next,end}, import}` | spans for `VICTORY_TIMELINE` | the non-diagnostics versions VIctory itself had (`timeline.rs:39-62`) | diagnostics. |
| `titlewrite::import`, `port_descriptors::{import, on, marks_address, hooked}` | wrapped `memcpy/memmove/memset`, or marked descriptor stores | `import` returns the address it was given, which is what the original did with the layer off (`titlewrite.rs:96-112`); `on()` is false | `host.rs:85-87` then binds the host's routines unchanged; `run.rs:174` skips the descriptor patch. |
| `shader_cache::{use_shader_cache, stale_counts, precompile}`, `pipeline::{use_pipeline_cache, save_pipeline_cache}`, `pipeline::known::{flush, flush_on_gpu_failure, count, keys, fingerprint, use_translations, make}` | host shader translation and pipeline caches; `victory warm` | empty; `precompile` returns an error string | no host pipeline exists. `victory translate/warm` do nothing; a boot does not call them. |
| `switched`, `frame_phase` (diagnostics only) | A/B switches; frame phase | present, return `None`/0 | compiled only with `--features diagnostics`, which this build does not use (below). |

Not provided and not needed (the build did not ask): `replay`, `capture`, `host`, everything else in
OLD's `victory-gpu/src/lib.rs`.

`CountingBackend` (`queue_backend.rs`) replaces the shim's `NullBackend` for this build. Reason (read):
`NullBackend` pushes every definition and queue chunk into a `Vec` (`backend.rs`, `Capture::timeline`), which
for a boot of minutes with 84,000 pipeline definitions (research/15) grows without bound. `CountingBackend`
validates the records, counts draws, dispatches, executes and recordings, keeps nothing, returns
`completes_immediately() = true` as `NullBackend` does (so `Signal` sets fences at once), and logs a line on the
first Present and every 60th.

## Memory model for this step

Measured/read: `xmem.rs` is unchanged and sees none of the removed machinery. It calls the facade only for the
notices above, `on_wine`, `console::current()` and `probe_mapping`/`switched`. Its state (`PAGES`, `Physical`,
`SHOWN`, sections, placeholder views, `VirtualFree` override) is its own, so the pagefile-section model keeps
working with no GPU copy. Title-side aliasing via `CopyPageMappingsBatchX` reaches `xmem::map_alias(es)`
through the shim's hooks (`d3d12x.rs:20-22` registers them at device creation; the facade forwards them).
Whether the title's first reads of aliased memory work is **not measured** (no run).

## Needed from `tessera-shim` (not edited)

1. **A way to switch off `#[no_mangle]` on `D3D12SerializeRootSignature`,
   `D3D12SerializeVersionedRootSignature`, `D3D12CreateRootSignatureDeserializer`** (`root.rs`) when the shim is
   linked into an executable: a Cargo feature `export-symbols`, default on, `#[cfg_attr(feature =
   "export-symbols", unsafe(no_mangle))]`, and the facade depends on it with `default-features = false`. Then the
   change to `victory-shader/src/emit/host.rs` can be reverted. (The shim's own Wine self-test and cdylib keep
   the exports.)
2. `NullBackend` retaining every chunk: a constructor that counts and keeps nothing would replace
   `CountingBackend`. Optional.
3. Everything else the boot needs from the shim that exists now is in `hooks.rs`, `log.rs` (`set_logger`),
   `frame.rs`, `diag.rs` (written by the shim's owner while this step ran): the build used them.
4. Side effect, measured: building `-p victory` also builds `tessera_shim.dll` (the shim's `cdylib` crate type)
   into `target-tessera/.../diag/deps/`. Harmless; it costs a link step.

## Build

`sh tools/build-windows.sh victory` (no argument still builds the shim as before). Environment as research/06:
toolchain 1.98.1 under `<work>/{cargo,rustup,xwin-cache}`, `CARGO_HOME`/`XWIN_CACHE_DIR`
inside the target dir, `--offline --locked`. Target dir `<work>/target-tessera`, command
`cargo xwin build --offline --locked --target x86_64-pc-windows-msvc --profile diag -p victory`.

Measured: ended with `Finished `diag` profile [optimized + debuginfo] target(s) in 11.00s` (that run reused
dependencies compiled by the earlier, failed runs; the first run compiled the dependencies up to `victory-hle`
in 29.8 s wall, `time`). Output `target-tessera/x86_64-pc-windows-msvc/diag/victory.exe`, 7,820,800 bytes
(`ls -la`). `x86_64-w64-mingw32-objdump -p` lists static imports of `d3d12.dll` and `dxgi.dll` (from the
`windows` crate in `victory-shader`), as the old exe had, so the launcher keeps the same DLL overrides.

**Profile and features.** `--profile diag`, **without** `--features diagnostics`. Reason (read): with that
feature the app compiles `replay.rs`, which needs `victory_hle::replay::play::{Options, ...}`, a re-export of
OLD's `victory-gpu::replay` (`lib.rs:25-28`). A stub of that replay API is a large job and not a boot need. What
is lost: `VICTORY_STACKS` (loader `stacks.rs` is `cfg(feature = "diagnostics")`), debug and trace log levels
(`victory-core/src/logging.rs:14`). The shim's own guard reports its call ring when no Present arrives for 30 s
(`diag.rs`), which is the stall tool here.

Linux: `cargo check --offline --workspace --exclude victory-loader --exclude victory-hle --exclude victory`
prints `Finished` (measured). **Plain `cargo check/test --workspace` no longer works**: `victory-loader` does not
compile on Linux (`crash.rs` uses `windows_sys` ungated; measured: 6 errors), and `victory-hle` and the app sit
behind it. Those three are workspace members (they need the shared lock and inherited keys) but not default
members, so a plain `cargo test` still works. The facade itself compiles on Linux.
Decision for the user: either use the `--exclude`s, or later gate the loader's `crash.rs` (a vendored edit).

## The launcher (`tools/run-tessera-boot.sh`, written, not run)

Same prefix (`$W/prefix`), wine (`$W/target-remap/bin/wine`), `systemd-run --user --scope` with
`MemoryMax=${MEM_MAX:-24G}`, `MemorySwapMax=${SWAP_MAX:-30G}`, refusal while `(diag|release)/victory.exe run`
exists, log `poc/run<N>-tessera-<time>.log` plus `.env`. Own cache and data directories
(`cache-tessera-boot`, `data-tessera-boot`) so the old checkpoint saves are untouched. The exe is started with
`run <title exe> --execute`, as before.

Switches of the old launcher, by what reads them now (read: grep over `vendor/victory-{core,loader,hle,app}`):

- **Still mean something:** `VICTORY_GAME_DIR`, `_CACHE_DIR`, `_DATA_DIR`, `VICTORY_LOG` (info; debug/trace need
  diagnostics), `VICTORY_MAP_THREADS` (`xmem.rs:1435`), `VICTORY_TITLE_PRIORITIES` (`kernel.rs`),
  `VICTORY_SECTION_WINDOW`, `VICTORY_STREAM_NOTICE` (`xmem.rs`; it now chooses between two no-ops),
  `VICTORY_FRAME_INTERVAL_MS` and `VICTORY_TITLE_FPS` (loader `frame_rate.rs`, `run.rs`, and the shim
  `frame.rs:40`), `WINEDEBUG`, `WINEDLLOVERRIDES`, `WINEPREFIX`.
- **Dead (nothing reads them):** `VICTORY_WINE_VIEW_INDEX`, `_TEXTURE_NO_WAIT`, `_RELAY`, `_WIDE_BACK`,
  `_CARD_REHASH_RUNS`, `_JOIN_COPIES`, `_INDIRECT_WINDOW`, `_RELAY_COPY`, `_CARD_STEPS`, `_CARD_AWAKE`,
  `_SHOW_AFTER`, `_AMBIENT`, `_THIN`, `_JOIN_PARTS`, `_UPLOAD_AHEAD`, `_CARD_BUFFERS_MIN_MB`, `_PAGE_WRITES`
  (only the GPU layer read it), `_PORT_DESCRIPTORS` (the facade's `on()` is false); `VICTORY_INDIRECT_BATCH`,
  `_D3D12_DRED` appear only in `replay.rs`, which is not built; `VKD3D_DEBUG` has no host D3D12 calls to affect.
  `VICTORY_STACKS` is dead in this build (needs diagnostics); the launcher passes it only if you set `STACKS`.
- **Gone with the recorder:** all `VICTORY_TESSERA_*`, `SAFE`, `AT`, `FRAMES`, `SCOPE`, `TRACK`, `DEFS_MEM`.

## What the log should show

If the boot works (guess for exact text; the shim's strings are read in `diag.rs`/`device.rs`): VIctory's
usual startup lines, then `tessera-shim: device created: version=0x20004 layout=newer backend=counting-null
(...) completes_immediately=true`, then one `ID3D12...::Name (0x..) is not written` line per unfilled slot the
title calls, once each; then `tessera-shim: first Present after N s`, `tessera: records so far present=1 ...`,
and every 60 Presents a `tessera-shim: presents=60 ... rate=...` line and a `tessera: records so far` line.
Research/17 expects the first Present about 0.66 s after device creation (measured in an old run, not here).

The first thing that shows it does not: no `device created` line means the title never reached
`D3D12XboxCreateDevice` (the HLE or loader failed earlier; the log's last lines say where); a `device created`
line and then no `first Present` within 30 s makes the shim's guard write its ring of last calls (a wait that
never ends, an unfilled slot the title spins on, or a read of memory the title found unmapped); a repeated
`a page mapping failed` line (`queue.rs:445`) means the alias path through `xmem::map_alias` fails; the same
read failing silently would appear as the title retrying one file read forever (plan hazard 2).

## What remains before a boot run

- The user's go-ahead (no run was made). Check `pgrep -af 'victory\.exe run'` first; the launcher does.
- Item 1 of "Needed from the shim" (optional for the boot, needed to drop the `host.rs` edit).
- `tessera-render` and `tessera-replay` have uncommitted edits by another agent; this step did not touch them.
