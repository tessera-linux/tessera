# 25. First live picture: the shim hands its batches to the native renderer, the picture reaches a window (2026-11-28)

Labels: **measured** (a command that was run here, named), **read** (file or function), **sourced** (a file on this machine or a URL),
**guess**. Written by an agent that must not use the GPU and did not start a game or a Wine run. **Nothing in the live path was run on a
device.** What was run: the pure-CPU tests, clippy and the three builds (below). One thing to own up to: `cargo test -p tessera-native`
and `cargo test -p tessera-render` also run tests that make a Vulkan device (`entries_work_without_wine`, and whatever
`without_dxil_spirv` does); I ran them once, by mistake of scope, before I noticed. Both passed. No window, no game, no Wine.

## What is wired

| Piece | Where | State |
|---|---|---|
| `UnixLibrary::connect_with`, `connect` (Windows), `submit_serial`, `wait_completed`, status mapping | `crates/tessera-shim/src/unix.rs` | read, CPU-tested with a fake library (`unix::tests`, 5 tests); the Windows-only loading code (`windows::load`) compiles in `tools/build-windows.sh victory` and is **not run** |
| Backend trait: `submit_serial`, `wait_completed`, `dedupe_shaders`, `status_line`; `BackendError::DeviceLost` | `crates/tessera-shim/src/backend.rs` | CPU-tested |
| Definitions lock released before the backend call; submits ordered by their own mutex; definitions kept for the next batch when a batch is refused | `Context::submit` | CPU-tested (`a_fence_waits_for_its_batch_and_definitions_survive_a_refused_batch`) |
| Pump thread (`LIVE_WAIT` loop) completing fences and bottom-of-pipe writes by serial | `Context::start_pump`, `completion.rs`, `queue.rs::apply_item` | CPU-tested (`completion::tests`, the fence test) |
| Shader container sent once (first pipeline carries the bytes, later ones a `ShaderRef`) | `pipelines.rs::make`, `object.rs::publish_with` | CPU-tested |
| `CreateGraphicsPipelineState` full state (blend, rasteriser, depth-stencil, layout, topology, targets, sample) | `pipelines.rs::graphics`, `plain_state` | CPU-tested on the offsets; **the console layout is not measured** (below) |
| Backend choice `TESSERA_BACKEND=null|native` (default null) | `vendor/victory-gpu-facade/src/device.rs` (the game), `crates/tessera-shim/src/device.rs` (the standalone DLL) | builds; not run |
| Title range from what the HLE reserved | facade `memory_notices.rs` (high-water mark), `unix::title_range` | CPU-tested |
| `Presenter` (own Wayland window, "tessera", letterboxed blit, vsync) | `crates/tessera-render/src/present.rs` | letterbox maths CPU-tested; the window is **not run** |
| Instance with the surface extensions only when a window is wanted | `device.rs` `GpuOptions { surface }`, `create_shared_gpu_with` | replay still calls `create_shared_gpu()` (headless) |
| Window fed at each present from the engine's own image (`Engine::presented_image`) | `live.rs` `show_in_window` | not run |
| Safety stop `TESSERA_LIVE_MAX_PRESENTS` | `live.rs` `Core::on_present` | not run |
| `LIVE_WINDOW` flag (ABI 3, additive) | `tessera-proto/src/native.rs`, `tessera-native/src/lib.rs` | |
| Launcher, build script, summary tool | `tools/run-tessera-live.sh`, `tools/build-native.sh`, `tools/run-summary.sh` | summary tool run on boot 5's log (below) |
| Wine self-test of the link | `crates/tessera-shim/tests/wine/live_selftest.c`, `build_live.sh`, `run_live.sh` | builds; **not run** |

## How the Windows side finds and calls the unix library

- **Read** (`unix.rs`, copied from `crates/tessera-native/tests/wine/pool_test.c`): `GetProcAddress(ntdll, "NtQueryVirtualMemory")` and
  `"__wine_unix_call_dispatcher"` (the export is a *variable* that holds the dispatcher's address; the code dereferences it, as the C test
  does); `NtQueryVirtualMemory(GetCurrentProcess(), "\??\<windows path>", MemoryWineLoadUnixLibByName = 1002, &res, 16)`; `res[1]` is the handle;
  `dispatcher(handle, entry, block)`.
- **Where the `.so` lies.** `TESSERA_NATIVE_SO` (a Windows path, e.g. `Z:<work>\tessera-native\tessera_native.so`) or, when unset,
  `tessera_native.so` in the directory of the running exe. **Measured earlier** (`crates/tessera-native/tests/wine/README.md`): under the `target-remap`
  Wine a `.so` beside the exe in `target/wine-test/` loads through `\??\Z:\...`; any directory works as long as the Windows path names it. So the launcher
  does not need the file beside `victory.exe`: `tools/build-native.sh` puts it in `<work>/tessera-native/`.
- **Its dependencies.** The library needs `libdxil-spirv-c-shared.so.2` (the console-shader converter). `tessera-native/build.rs` sets the cdylib's RUNPATH to
  `$ORIGIN` (**measured**: `readelf -d` shows `RUNPATH [$ORIGIN]`, and `ldd` on the copy in `<work>/tessera-native/` resolves the converter beside it),
  `build-native.sh` copies the converter there, and the launcher also exports `LD_LIBRARY_PATH` to that directory. `libwayland-client.so.0` and `libvulkan` are the
  system's.
- **Features.** `tessera-native` had no way to turn the converter on: it now has `dxil-spirv` (needs `DXIL_SPIRV_DIR` at build time) and `window`
  (default). `tools/build-native.sh` builds `--release --features dxil-spirv,window` into its own target directory (`target-tessera-native`), so a rebuild
  of other things never replaces what a run loaded. **Measured**: it finished (`Finished release`), RUNPATH as above.

## The run-time title range (task item 1)

- The renderer's copy stage reads title memory by address and refuses any address outside the range it was given (drop reason "buffer view outside the
  title's mapped range"). The old guess was `0x10000..0x10e2530000` (67.5 GiB, **measured** from the run-3 trace's page table, research/07).
- **Derived now** (`unix::title_range`, **read** and CPU-tested): the facade's `memory_notices.rs` keeps the highest end (`at + len`) of every range the HLE
  announces through its notices (`title_memory_allocated`, `_placeholder`, `_remapped`, `_view`, `title_view_shown`, all called from `xmem.rs`). At device
  creation the range is `[0x10000, end)`, `end` = 1.5 x that high-water mark rounded up to a GiB, **at least 128 GiB** (a little under twice the recorded
  span), **at most 1 TiB** (the HLE's default XMem range ends at `2^40 - 1`: `xmem.rs::address_range`, field 0; a title that asks with a field may go up to
  `2^46`, which is outside what is derived). `TESSERA_TITLE_RANGE=<base>:<span>` overrides. The start-up line says which rule gave the range.
- **Not known**: whether the card accepts a sparse mirror of more than the 67.5 GiB that was replayed (the pool test went to 10 GiB, the replay to 67.5 GiB).
  The default of 128 GiB is therefore **untested above 67.5 GiB**. If `LIVE_INIT` answers `BAD_ARGUMENT`, the library's line names the reason; lower it with
  `TITLE_RANGE=0x10000:0x1200000000` (72 GiB).
- **Not covered**: memory the shim itself allocates with Rust's allocator and that a draw reads. `AllocateFromCommandAllocatorX` (`list.rs::allocate_upload`) uses
  `alloc_zeroed`, whose addresses under Wine are not measured; if the title draws from them they land outside the range and the draw is dropped with the
  reason above and the address. First thing to look at if a picture has holes. The same holds for `CreateHeap` memory (`Memory::new`).

## Status mapping, fences, the pump (task item 1, read)

- `LIVE_SUBMIT`: OK gives the serial; `BAD_RECORDS` gives `InvalidRecords`; `DEVICE_LOST` and `NOT_LIVE` give `DeviceLost` (logged once:
  "the native renderer is lost"); any other status gives `NotConnected` (logged). `DeviceLost` is answered `S_OK` to the title (it runs on without a
  picture); everything that waits for a serial completes at once from then on (`Completions::complete(u64::MAX)`); with the default
  `TESSERA_LIVE_ON_LOST=exit` the unix library ends the process with status 87 before that matters.
- A `Signal` registers `(serial, fence, value)` (the fence is kept alive with a reference); an `Execute` registers its bottom-of-pipe writes (collected at
  submit, timestamps resolved when applied). The pump thread calls `LIVE_WAIT { after: last, timeout 100 ms }` and applies what `completed` has reached, in
  registration order. A serial that has completed already when its item is registered is applied at once.
- `Wait` records still hold nothing back (the engine ignores them: known gap 8 of research/21).

## Gap 1: pipeline state of `CreateGraphicsPipelineState` (task item 2)

- **Read**: the shim now reads the whole `D3D12_GRAPHICS_PIPELINE_STATE_DESC` (PC x64 layout, offsets asserted at compile time: blend at 120, rasteriser 452,
  depth-stencil 496, input layout 552, topology 572, targets 576, depth format 612, sample 616) when the 656 bytes are readable (`VirtualQuery`), checks the
  values (`NumRenderTargets <= 8`, topology type `<= 4`, sample count 1 to 16, fill and cull modes `<= 3`, input layout `<= 256` elements) and records the same
  subobjects the stream path records, with the same byte forms (blend 332 bytes, rasteriser 44, depth-stencil 52, targets 36 as count then eight formats,
  sample 8, input layout in the shim's own encoding). The first three such pipelines are logged with a summary of their state. A description that fails the checks
  falls back to the head alone and says so.
- **Measured earlier, and it changes the weight of this gap**: the recorded title made **no** plain graphics pipeline: of 84,244 pipelines, 2,742 are compute
  and 81,502 come from streams (research/07). So this fix is correct by reading and tested on offsets, but **the title is not expected to use it**. The
  console layout of the description beyond the head is **not measured** (a guess that it equals the PC one; the head is known to).

## Gap 3: shader containers (task item 3)

- The smaller change was chosen: no new entry. With a backend that says `dedupe_shaders()` (the native one) the first pipeline that uses a container carries its
  bytes as a stage subobject (as before) and later pipelines carry a `ShaderRef { stage, hash }` with the BLAKE3 of the bytes, the same hash the native side
  uses (`Pipelines::add_shader`). The "seen" set lives in the definitions state and is updated **under the definitions lock in the same step that writes the
  record**, so a reference never precedes the container in the stream, and only after the record was written. The null backend keeps the bytes in every
  pipeline (its trace file needs them: `the_null_backend_keeps_the_bytes_in_every_pipeline`).
- Effect, **arithmetic from the measured trace figures** (84,246 pipelines, 19,104 distinct containers, 197.8 MB distinct): the bytes crossing fall from
  "every container once per pipeline that uses it" to 197.8 MB in all. The periodic line reports `containers sent`, `named by hash` and the MiB each saved.
  Cost: one BLAKE3 of every shader the title passes (about 2 per pipeline); **not timed**.

## Memory (task item 7)

**Measured** (`free`, by the coordinator): 12 to 27 GiB in use over boot 5's 154 s. **I could not measure anything**; what I did is read the shim and facade for
what they keep, fix what grows without need, and add figures so the next run shows the split.

Read, in the order of how much I think it matters (all **guesses about size**, **facts about structure**):

1. **Pipeline objects kept their whole state, shader bytes included, for as long as the pipeline lived** (`Pipeline.state`, copied with `to_vec` in
   `Bytecode::store`). Structure: certain. Size: 84,246 pipelines x their shaders; with the measured 19,104 containers of 197.8 MB distinct, every pipeline holds
   its own copy of 1 to 2 containers, so a figure of several hundred MB to a few GB is the arithmetic, **not measured**. **Fixed**: the object keeps nothing
   (the state is only in the creation record).
2. **The definitions buffer grew to the largest burst and stayed**: all definitions wait in one buffer until a queue operation sends them; during the boot's
   pipeline creation that buffer held the inline shader bytes of everything since the last submit, and never gave the storage back. **Fixed**: after each batch the
   buffer is emptied and shrunk to 8 MiB; with the shader dedupe the burst is at most 197.8 MB in all.
3. **Committed resource memory is zero-filled by the shim, which touches every page** (`Memory::from_allocator`: `write_bytes(0, size)` on memory from the
   title's allocator). Structure: certain. Whether this is a large part of the 15 GiB: **unknown**; the recorded title had 49,873 resources, of which 3,963 buffers
   are at title addresses (1.0 GiB) and the 45,898 textures describe 22.4 GiB of title memory (research/07); which of them are committed (shim allocation) and
   which are placed in the title's own memory is **not in my reading**. Not changed (the title's allocator can hand out memory that is not zero, and a console's
   would not): `TESSERA_SHIM_ZERO_RESOURCES=0` turns the fill off for one A/B boot, to see what it costs. The periodic line shows `resource memory zero-filled`.
4. Per-list record buffers: reused on `Reset` and freed with the list, but never shrunk; a list that once recorded a burst keeps it. Counted now
   (`record buffers`), not changed.
5. Not growing: the diag ring (32 entries), the memory ring (64), the unfilled table (fixed), the texture-answer set (capped at 2,000), the rejection table (by call
   site). `NullBackend` keeps up to 512 MiB by design but the game uses the facade's counting backend, which keeps nothing.

New figures on the periodic shim line (every 60 presents): `rss=<MiB> private=<MiB>` (Windows `K32GetProcessMemoryInfo`: working set and page-file usage; under
Wine these come from Wine's own counters, **not checked against `free`**), `shim retains: resource memory zero-filled, record buffers, pending definitions,
shader hashes, containers sent / named by hash`, and the backend's counters. The live line adds the renderer's `process rss`, textures charged and refused, and
image memory.

## The window and MangoHud (task item 4)

- `Presenter` follows the API proposed in research/22 (section 4) with the changes the live path needs: the engine thread copies the presented image
  (`vkCmdCopyImage`, on the engine's queue, waited for) into one of two images the presenter owns, and the window thread blits the newest, letterboxed, linear, to a
  `B8G8R8A8_UNORM` swapchain (FIFO unless `TESSERA_WINDOW_VSYNC=0`), so the engine never waits for the display and never races the title's next frame on the same
  image. Two images busy means the frame is dropped and counted. Everything that touches Wayland or the swapchain runs on the window thread; both threads submit on
  the one queue under `Gpu::lock_queue`; swapchain re-creation waits for the queue only (not `vkDeviceWaitIdle`).
- Closing the window does not end the process (research/22, measured in the experiment): the thread releases swapchain and surface, the engine sees `Closed` and goes
  on. The title's own (XWayland, Wine) window is separate and stays empty; research/22 listed the risks (two windows; keyboard focus; input is read from the
  controller without a focus test, the keyboard needs the Wine window focused: **not measured**).
- The instance gets `VK_KHR_surface` and `VK_KHR_wayland_surface`, the device `VK_KHR_swapchain`, **only** when the window is wanted (`LIVE_WINDOW` and not
  `TESSERA_WINDOW=0`); replay is unchanged. If the loader lacks them the device is made without and the renderer says "no window (...)".
- The presented image of the title is `R8G8B8A8_UNORM` 3840x2160 (research/21, measured); the copy needs `BLIT_SRC | TRANSFER_SRC | TRANSFER_DST` for the format,
  otherwise the window reports `Unsupported` in the log and shows nothing.
- **MangoHud.** `/usr/bin/mangohud` 0.8.4 and `/usr/share/vulkan/implicit_layer.d/MangoHud.x86_64.json` (**sourced**: the file, read here) declare the layer with
  `"enable_environment": {"MANGOHUD": "1"}`; the Vulkan loader turns an implicit layer on when its variable is set in the environment of the process that creates the
  instance (the loader's documented behaviour; **not re-checked here**). That process is the Wine process, through `tessera_native.so` (which makes the instance), so the
  launcher exports `MANGOHUD=1` and `MANGOHUD_CONFIG=fps,frametime,frame_timing,cpu_stats,gpu_stats,vram,ram,position=top-left,font_size=22` (option names checked
  against `/usr/share/doc/mangohud/MangoHud.conf.example`: `fps`, `frametime`, `frame_timing` (graph), `cpu_stats`, `gpu_stats`, `vram`, `ram`, `position`, `font_size`)
  when `HUD=1` (default). Whether Wine's start-up passes it to the unix side: research/22 **measured** that the unix side sees the Linux environment (`WAYLAND_DISPLAY` was visible
  to the Rust side and unset on the PE side), and `systemd-run --scope` keeps the caller's environment as the boot launcher relies on for `WINEPREFIX`; that
  `MANGOHUD` itself arrives is therefore expected and **unmeasured**. The swapchain is made with `COLOR_ATTACHMENT` in its usage when the surface allows it (a guess that an overlay
  layer may need it). If the overlay does not show: `HUD=0` and report; MangoHud inside a Wine process on a native Wayland swapchain has not been seen here.
- Why the PE side saw `WAYLAND_DISPLAY` unset is unexplained (research/22). The shim's own variables (`TESSERA_BACKEND`, `TESSERA_NATIVE_SO`, `TESSERA_TITLE_RANGE`,
  `TESSERA_WINDOW`) are read on the PE side like the `VICTORY_*` ones, which the boot launcher passes; everything else is read by the unix library from the Linux environment.

## The launcher and the tools (tasks 5 and 6)

- `sh tools/run-tessera-live.sh` (options in its header): same prefix, wine, scope and limits, same refusal while `victory.exe` runs, same `DATA` guard as the boot
  launcher. It exports the native backend, `TESSERA_DATA_DIR=<work>/tessera-data`, `TESSERA_TEXTURE_BUDGET_GIB` (3), `TESSERA_LIVE_PRESENT_EVERY` (120: each
  picture file is about 33 MB), **`TESSERA_LIVE_MAX_PRESENTS` (600)**, `TESSERA_INDIRECT=auto` (the clamp on; `INDIRECT=off` drops every indirect command),
  `TESSERA_LIVE_ON_LOST=exit`, the window and the HUD. After the run it prints the exit status in words (87 device lost; 86 native backend could not start; 2 refused
  setting; 137 killed by the scope's limit), the kernel's amdgpu fault line count before and after, and the summary table.
- After `MAX_PRESENTS` presents the native side submits no GPU work for later `Execute` records and counts only; the title goes on running (its fences still complete),
  so the process does not end by itself: end it yourself when you have seen enough. (The limit is checked per present: the 600th present's picture is the last.)
- `sh tools/run-summary.sh <log>`: one fixed table (elapsed, presents and rate and executes per 30 s bucket with the process memory of the bucket's last line, draws and
  dispatches per frame per bucket, refusals, unfilled slots with the top of the last report, exceptions, breakpoints, stall reports, and for live runs the copy stage, issued and dropped,
  unready and preflight-refused, textures charged and refused, image memory, window, the backend's counters and the shim's retained memory). **Run on
  boot 5's log** (`poc/runtb5-tessera-200238.log`): it printed 1,800 presents, 154.55 s, 752,550 draws and 780,128 dispatches over 1,800 presents (matching the numbers
  in the task), 28,139 unfilled-slot calls (25,450 `DeserializeGraphicsPipelineStateX`, 2,689 `DeserializeComputePipelineStateX`), 0 refusals, 0 exceptions, 0 stalls, and a
  rate that falls from about 25 per second (30 to 60 s) to 2.7 to 7.5 per second after 90 s. The live columns were checked on a made-up log only (the format of the live
  lines is what the code writes, not what a run has written).

## What to do, in order

### Before the game (no game running; each one starts and ends by itself)

1. `sh tools/build-windows.sh victory`, `sh tools/build-windows.sh shim`, `sh tools/build-native.sh`, `sh crates/tessera-shim/tests/wine/build_live.sh` (done here; redo after any change).
2. **Replay regression** (as in research/21): `TESSERA_TEXTURE_BUDGET_GIB=3 tessera-replay <run-3 trace> --frame1`: 9,381 of 9,386 issued, `0 emptied for the budget`.
   Nothing in the replay path changed except `create_shared_gpu` now being a wrapper; this is the check that it still makes the same device.
3. **The ignored live test, headless**: `cargo test -p tessera-render --features dxil-spirv --test live -- --ignored` (with `DXIL_SPIRV_DIR`): zero dropped, zero refused, pictures equal the scene's promise.
4. **The same with the window**: `TESSERA_TEST_WINDOW=1 cargo test -p tessera-render --features dxil-spirv,window --test live -- --ignored --nocapture`. Expect a window titled
   "tessera" with the triangle, kept for 8 s, and the lines `tessera-live: window up: ...` and `... window 1 shown, 1 copies, 0 dropped ...`. This is the synthetic scene drawn into the window by the same
   `Live` and `Presenter` the game will use. Look at it; close it by hand once (the line `the compositor asked the window to close` and the test still ends).
   With MangoHud: the same command with `MANGOHUD=1 MANGOHUD_CONFIG=fps,frametime,frame_timing,cpu_stats,gpu_stats,vram,ram` in front: the overlay should show on the window.
5. **The Wine pool tests with ABI 3** (research/21 step 3): `crates/tessera-native/tests/wine/build.sh` then `pool_test.exe` and `fault_test.exe` as in its README (their C blocks already pass ABI 3).
6. **The Wine self-test of the live link**: `sh crates/tessera-shim/tests/wine/run_live.sh 120 5`. It runs the shim DLL with `TESSERA_BACKEND=native` under Wine: expect `native renderer up: pid .. device AMD Radeon RX 6800`,
   `live_selftest: 120 frames; fence wait mean ... ms`, `live_selftest: OK`, a window on screen (empty: **it draws nothing**; the triangle is step 4), exit status 0. It proves: the library loads under
   Wine through the path above, INIT and LIVE_INIT, `LIVE_SUBMIT` with real batches (a list, Execute, Signal, Present), the pump completing fences, the window thread running next to Wine. A
   failure line "the fence did not reach N within 20 s" means the pump or the renderer did not complete a batch.
   `HUD=0 WINDOW=0 sh .../run_live.sh` runs it without window and overlay if the window is the problem.
7. Check `journalctl -k -b --no-pager | grep -cE 'amdgpu.*(page fault|timeout|reset)'` after each, as before.

### The first live run

```
sh tools/run-tessera-live.sh          # RUN=live, 600 presents of GPU work, window on, MangoHud on, texture budget 3 GiB, clamp on
```
Shorter first: `MAX_PRESENTS=60 RUN=live1 sh tools/run-tessera-live.sh`. Watch free memory (`free -m`): the scope's limit is 24 GiB, the title's memory plus the renderer's pool (4.5 GiB) and device mappings.

**What the log should show**, in order (grep the colour-stripped log):

1. `tessera: native backend: title range 0x10000..0x.. (1.5 x the highest title memory reserved so far; highest title memory seen 0x..), unix library Z:\...`
2. `tessera-live: device AMD Radeon RX 6800 (RADV NAVI21); title range ..; pool 4608 MiB; picture every 120 presents in .../tessera-data/live; window on; present limit 600`
3. `tessera-live: window up: surface format .. present mode .. swapchain 1280x720 x3 images` (the window appears; MangoHud on it).
4. `tessera-shim: native renderer up: pid .. device AMD Radeon RX 6800`, `tessera-shim: device created: ... backend=unix-library completes_immediately=false`.
5. `tessera-live: present 1: executes .., draws issued I dropped D (unready pipelines U, ...), ... copy stage S slots (...) T ms ...; textures ..; image memory ..; process rss .. MiB; window 1 shown ...`
   for presents 1, 2, 3 and every 120th. First presents: `unready` large and falling, `dropped` about `unready` plus the replay's known few (research/21).
6. `tessera-shim: presents=60 elapsed=.. rate=../s executes=.. ...; rss=.. private=..; shim retains: ..; native=running submitted=.. completed=..` every 60 presents. `completed` follows `submitted`.
7. `tessera-live: present limit 600 reached (...)` and then only `GPU work stopped at the limit; counting only`; the window keeps the last picture.

**What the window should show**: the title's presented 3840x2160 picture, letterboxed, probably dark or a boot screen at first (research/21 guess), MangoHud's fps/frame-time graph/CPU/GPU/VRAM/RAM in the top left. Whether the title gets past its start-up screens with the native backend's pacing is **not known**.

**Failure signatures**

| Signature (log or exit) | Meaning (read in code) | Do |
|---|---|---|
| exit 86, `the native backend cannot start: INIT answered status 1` | the `.so` is of another ABI | rebuild with `build-native.sh` |
| `loading the unix library Z:\..: NTSTATUS 0xc...` | Wine could not load the path (missing file, or a missing library such as the converter) | check `ls`, `ldd` on the file; `LD_LIBRARY_PATH` |
| `this is not Wine (ntdll has no __wine_unix_call_dispatcher)` | not run under Wine | |
| `LIVE_INIT answered status 3 NO_VULKAN` | no device or a required extension missing | the library's own line above it |
| `LIVE_INIT answered status 5 BAD_ARGUMENT` | the title range was refused (too large for the card's sparse space, or unaligned) | `TITLE_RANGE=0x10000:0x1200000000` |
| `tessera-live: no window (...)` | no Wayland socket in the unix side's environment, or the loader has no `VK_KHR_wayland_surface`; the run goes on with pictures as files | check `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` |
| `the queue family N of the renderer's device cannot present to this surface` | the window cannot use the engine's queue | `WINDOW=0`; report |
| `tessera-live: DEVICE LOST: ..` then exit 87 | a submission did not finish in 10 s (`TESSERA_LIVE_FENCE_TIMEOUT_MS`) or the driver reported loss | the counters before it in the last present line; `journalctl -k`; rerun with `INDIRECT=off`, then `BLOCK_PIPELINES=1` |
| `tessera-live: panic while processing batch N; the renderer stops` | a bug in the renderer; the title runs on, fences complete, no more pictures | the text before it |
| drop reasons "buffer view outside the title's mapped range" with addresses | the title range is too small or the data lives in shim-allocated memory | compare the address with the range; `TITLE_RANGE` |
| `unready` stays high | pipelines not built (four workers; 84,246 defined, about 1,506 distinct states) | wait, or `BLOCK_PIPELINES=1` |
| `unreadable` equals `slots` in the copy stage | `process_vm_readv` and `/proc/self/mem` are both refused under Proton | the one thing the copy stage cannot work around (research/21) |
| `tessera-shim: a thread blocks for fence value N` with no progress, then `STALL` | the pump does not complete: LIVE_WAIT, or a batch that never finishes | `native=` counters: `completed` stuck below `submitted` |
| `window ... dropped` large | the window thread is slower than the presents (vsync) | `TESSERA_WINDOW_VSYNC=0`, `TESSERA_WINDOW_EVERY=2` |
| exit 137 | the scope's memory limit | `MEM_MAX`; see the memory section |
| a log with no `tessera-live:` lines | `TESSERA_BACKEND` did not reach the facade (the PE side did not see it) | `strings` the `.env` file; the run was a null boot |

## Known gaps, ranked by how likely they are to bite the first run

1. **Nothing here ran under Wine or on the card**: the Windows-side loading code, the pump and the window are tested only by fakes and by reading.
2. The title range above 67.5 GiB is untested; shim-allocated memory (command-list upload memory, heap memory) may lie outside it.
3. The sync stage makes every `Execute` and `Present` wait for translation; with the copy stage re-reading the 39.8 MB heap per submission (research/21 gap 4) the title may crawl. The `copy stage ... ms` figure says.
4. First frames have holes (pipelines build on demand).
5. Memory: see the section above; the first live run adds the renderer's pool (4.5 GiB) and the device mappings on top of whatever the shim holds.
6. The window is a second window beside Wine's own; keyboard focus is unmeasured; HUD under Wine unmeasured.
7. Gap 7 and 8 of research/21 stand (GPU output never reaches title memory; waits and queries are ignored).
8. `CreateGraphicsPipelineState` console layout (not used by the recorded title).
9. Window option (b2) (draw on Wine's own window) is not built; `PresentTarget::WineX11Drawable` returns an error.

## Commands run for this note

All with the game not running (`pgrep -af 'victory\.ex[e]'` printed nothing before each build). `cargo test -p tessera-shim --locked --offline`: 56 passed.
`cargo clippy --no-deps -D warnings --all-targets` on tessera-proto, tessera-shim, tessera-render (default, `window`, `dxil-spirv,window`), tessera-native, victory-gpu: clean.
`sh tools/build-windows.sh victory` and `shim`: finished, no warnings. `sh tools/build-native.sh`: finished. `sh tools/policy-check.sh`: `policy: clean`.
`Cargo.lock` changed: ten packages for the window (wayland-client, -protocols, -backend, -sys, -scanner, dlib, downcast-rs, pkg-config, quick-xml, scoped-tls) and `blake3` for the shim.
