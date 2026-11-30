# 04 - Native renderer mechanics (Rust unix library, threads, Vulkan memory, presentation, descriptors, crates)

Date: 2026-11-28. Machine: RX 6800 (RADV NAVI21), Mesa 26.2.5-arch1.1, Wine 11.20 (`target-remap/bin/wine`, prefix
`<work>/prefix`), rustc/cargo 1.99.1 (Arch system package, no rustup), Hyprland/Wayland session.

Labels: **[measured]** = I ran it here (command and output in the experiment READMEs, or quoted below);
**[sourced]** = URL given; **[guess]** = not checked. **Every timing is ONE run unless stated**; where I have two samples
both are given and they disagree in places. No control in the same time window was run, so differences between
runs of a few percent mean nothing.

Code that proves something is in `<clones>/tessera/experiments/`:

| Dir | Question | README holds |
|---|---|---|
| `rust-unixlib/` | 1, 2 | build, run, full output |
| `vk-placed-map/` | 3 | build, run, native and in-Wine output |
| `wayland-vk-swapchain/` | 4 | build, run, output |

Scratch builds and downloads are under
`<scratch>/native-research/`.
The game was not running (`pgrep -f '(diag|release)/victory.exe run'` printed nothing before each Wine run). I did not
kill anything. A wineserver (pid 199124, `target-remap/bin/wineserver -p2`) was already running before this work (it is
listed in NOTES.md as left over from an earlier session); my runs attached to it.

---------------------------------------------------------------------------------------------------------------

## 1. Rust `cdylib` as a Wine unix library

**Result: works [measured].** A Rust `cdylib` exporting

```rust
#[no_mangle] #[used]
pub static __wine_unix_call_funcs: [extern "C" fn(*mut c_void) -> u32; 9] = [add, tid, noop, ...];
```

is found and called exactly like `export_helper.c`: `NtQueryVirtualMemory(MemoryWineLoadUnixLibByName = 1002)` on
`\??\<path>\tessera_probe.so`, then `(*__wine_unix_call_dispatcher)(handle, code, args)` from the PE side.

- Exported symbol check: `nm -D tessera_probe.so | grep wine` -> `0000000000056630 D __wine_unix_call_funcs`.
- Build: plain `cargo build --release`, `crate-type = ["cdylib"]`, **no dependencies** (std plus an `extern "C" { fn syscall }`
  declaration). 0.24 s build.
- Output of the PE caller (`run1.txt`, full text in `experiments/rust-unixlib/README.md`):

```
load unix library: status 0
Q1 add(40,2): status 0 out 42
Q1 tid: status 0 linux tid 237868 pid 237868; Windows GetCurrentThreadId 36 GetCurrentProcessId 32
```

  So entry 0 added two numbers; entry 1 returned the calling thread's Linux tid (here equal to the pid: the PE main
  thread is the Linux main thread of the process).
- Rust `std::thread`, `Mutex`, `println!` and atomics all worked inside the library (see question 2). `println!` from the
  unix side lands on the same stdout as the PE side's `printf` (used in `vk-placed-map`).

**PE caller in C (mingw): works [measured]** (`x86_64-w64-mingw32-gcc -O2`, `pe/probe.c`).

**PE caller in Rust for `x86_64-pc-windows-gnu`: NOT possible here, not proven [measured failures].**
- `rustup` is absent; `/usr/lib/rustlib/` holds only `x86_64-unknown-linux-gnu`.
  `cargo build --target x86_64-pc-windows-gnu` -> `error[E0463]: can't find crate for std ... the x86_64-pc-windows-gnu target may not be installed`.
- Attempt 2 (no sudo): downloaded `https://static.rust-lang.org/dist/rust-std-1.99.1-x86_64-pc-windows-gnu.tar.xz`
  (27.1 MB; its `git-commit-hash` 58cf8f9c35b3... equals this rustc's commit) into a private sysroot and built with
  `RUSTFLAGS="--sysroot <private>"`. Result: `error[E0514]: found crate compiler_builtins compiled by an incompatible version of rustc`
  (both say "rustc 1.99.1 (58cf8f9c3 2026-10-13)"; Arch's rustc carries an extra distro version string) and
  `error[E0462]: found staticlib std instead of rlib or dylib` (the libstd `.dll.a` import library in the tarball).
- Attempt 3 would be `RUSTC_BOOTSTRAP=1 cargo build -Zbuild-std=std,panic_abort` on the downloaded `rust-src`. I
  downloaded `rust-src-1.99.1`. A build using the nightly-only flag on the stable compiler remains unmeasured.
- Ways forward (not done): install rustup in the home directory (no sudo needed, but it adds a second toolchain next
  to the system one) and `rustup target add x86_64-pc-windows-gnu`; or write the shim as `no_std`/`-Zbuild-std` on nightly;
  or keep the PE side in C until the shim grows. Ask the user which.

Caveat [guess]: a unix call runs on the PE thread's Linux stack. Wine's unix stack size for that was not looked up or
tested with a deep Vulkan call chain (the ash tests in question 3 worked, including `vkCreateDevice`).

---------------------------------------------------------------------------------------------------------------

## 2. Threads and hand-off cost

All numbers from `experiments/rust-unixlib/` inside Wine, PE main thread = the caller. One run for the first output
(`run1.txt`), a second run (`run2.txt`) after adding a cached-tail push; both shown where they differ.

### 2a. A plain `std::thread` created from a unix-library entry [measured]

- The entry did `std::thread::Builder::new().spawn(...)`; the thread ran a pure-Linux xorshift loop and wrote a counter
  into PE-owned shared memory. The entry returned immediately.
- Worker's Linux tid 237956, same pid 237868 as the caller (tid 237868). Windows threads: 3 PE threads doing
  `VirtualAlloc` / `Sleep(1)` / `VirtualFree`, meanwhile.
- Progress sampled every 0.4 s (worker rounds; PE iterations of the three threads):

```
t=0.4s 4717 / 375 374 373     t=1.2s 14089 / 1122 1126 1122    t=2.0s 23473 / 1873 1876 1873
```

  The worker and all PE threads kept progressing at constant rates (about 11.7k rounds/s; about 940 iterations/s each).
- `join` from a second entry worked; the worker's final checksum equals a recomputation on the PE side (`yes`).
- Exit with the worker still running (`probe.exe leak`): the process ended, exit status 0, 3.6 s wall time (no hang).
- Not tested: panics inside the library, Wine calls from the native thread (the design avoids them; the thread's `%gs`
  is inherited from the creating thread [guess], so any Wine call from it is suspect), thread priorities.

### 2b. One unix call round trip [measured, 1,000,000 calls each]

| Call | run 1 | run 2 |
|---|---|---|
| noop unix call (PE -> dispatcher -> entry -> return) | 6.9, 6.9, 6.9 ns | 7.0, 6.9, 6.9 ns |
| add (reads/writes an args struct) | 7.3 ns | not repeated |
| (scale) `GetCurrentThreadId()` | 1.6 ns | not repeated |

The timer is `QueryPerformanceCounter` over the whole million (granularity 100 ns, so per-call figures are averages).
A unix call here is a stack switch plus an indirect call, not a kernel entry [guess from the number; Wine's
`unix_call_dispatcher` source was not read].

### 2c. Lock-free ring hand-off to a native consumer thread [measured]

SPSC ring in shared memory, 4096 records of 64 B, `#[repr(C)]` shared by C and Rust. Producer = PE main thread
(release store of `head`), consumer = Rust `std::thread` spinning.

| Measure | run 1 | run 2 |
|---|---|---|
| push, producer reads consumer's `tail` every push | 43.4 / 43.3 / 43.2 ns per record | not run |
| push, producer caches `tail` (re-reads only when full) | not run | 30.1 / 28.6 / 29.4 ns per record |
| ping-pong (push, wait for consumer's ack) | 150.4 ns per round trip (200,000) | 133.0 ns |

Time until all 1M records were consumed equalled the producer time to within 0.4 ns/record (consumer keeps up).

### 2d. Sleeping consumer, wake through a unix call [measured, two samples that disagree]

The consumer spins 2000 iterations then futex-waits on a flag; the PE side writes a record, checks the flag after a
`SeqCst` fence and, if set, clears it and makes a unix call that does `FUTEX_WAKE`. 2000 pushes, each after 2 ms idle.

| | run 1 | run 2 |
|---|---|---|
| push -> consumer ack, mean | 52,100 ns | 6,135 ns |
| push -> ack, max | 4,553,100 ns | 66,400 ns |
| wake path (fence + check + unix futex wake), mean | 35,593 ns | 1,411 ns |

The two runs differ by 8x in the mean; I did not find out why (not measured: CPU frequency, load, C-state). Treat the
wake latency of a sleeping consumer as "between 6 us and 52 us mean, tail up to milliseconds" and design so that the
frame path does not depend on it.

### What the numbers say for the shim

- A bare unix call (about 7 ns) costs LESS than one 64-byte ring record (30-43 ns) because the ring write drags a cache
  line to the consumer. So "call the renderer per D3D call" is not expensive in call overhead. Its cost is that the
  renderer's work then runs on the title thread (serialised) and that every call carries its arguments.
- Recording, then handing over once per batch beats both: append records to a thread-local (or per command list)
  buffer with plain stores (no atomics, no call); cross the boundary once per `ExecuteCommandLists` / `Present` / fence
  with one unix call or one ring push (about 30-150 ns, thousands per frame at most), and wake the worker only when it is
  asleep.
- Whether the renderer wants its own threads: the thread survives and runs correctly (2a), so a pool is possible.

---------------------------------------------------------------------------------------------------------------

## 3. Vulkan from the Linux side of a Wine process

Experiment: `experiments/vk-placed-map/` (ash 0.38.0, libc 0.2). The same code run natively and inside Wine (as a unix
library, area = `VirtualAlloc(MEM_RESERVE|MEM_COMMIT)` of 1280 MiB at `0x8e0000`). Native `libvulkan`/RADV was used
from the unix library (not winevulkan): instance, device, `VK_KHR_external_memory_fd`,
`VK_EXT_external_memory_dma_buf`, `VK_KHR_map_memory2`, `VK_EXT_map_memory_placed` all created without error in both.

### Features (vulkaninfo, and the same values read back through ash in both runs) [measured]

```
VkPhysicalDeviceMapMemoryPlacedFeaturesEXT:  memoryMapPlaced = true   memoryMapRangePlaced = false   memoryUnmapReserve = true
VkPhysicalDeviceMapMemoryPlacedPropertiesEXT: minPlacedMemoryMapAlignment = 0x00001000
```

**`memoryMapRangePlaced` is false.** By the spec [sourced:
https://registry.khronos.org/vulkan/specs/latest/man/html/VkMemoryMapInfo.html, VUIDs 09571/09572] a placed map then must
use offset 0 and size `VK_WHOLE_SIZE` (or exactly the allocation size). So **valid use of (b) cannot map a sub-range of
an allocation at a chosen address**.

### Results [measured, one run each; native and Wine agree within noise]

| Method | What | Native | In Wine |
|---|---|---|---|
| (a) fd + `mmap(MAP_FIXED)`, 64 MiB allocation, 1024 shuffled 64 KiB pieces + 1 alias of piece 0, type D | per mmap | 2.50 us | 2.66 us |
| (a) same, type E (system, cached) | per mmap | 2.45 us | 2.39 us |
| (a) cross-check through the driver's own pointer, alias coherence | | 0 wrong, alias sees write | 0 wrong, alias sees write |
| (b) whole 64 MiB allocation placed at base, type D / E | `vkMapMemory2KHR` call | 5.8 us / 5.6 us | 6.3 us / 5.8 us |
| (b) 4096 separate 64 KiB allocations each placed at a shuffled slot, type E | allocate / map / unmap(reserve) / free, each | 18.0 / 3.9 / 3.5 / 9.4 us | 16.9 / 3.8 / 3.5 / 9.5 us |
| same, type D | allocate / map / unmap / free | 15.0 / 3.7 / 3.9 / 13.8 us | 11.8 / 3.8 / 3.5 / 13.8 us |
| (b) 16384 separate 64 KiB allocations, type E | allocate / map / unmap / free | 29.0 / 4.1 / 4.1 / 21.6 us | 29.0 / 4.1 / 3.6 / 24.0 us |

- All 4096 and 16384 allocations succeeded (no `maxMemoryAllocationCount` problem; the device reports 4294967295 and
  the limit that would bite first was not found). Data written through each placed address read back correctly (wrong = 0).
  VMAs while 16384 were mapped: 16,605 (native) / 16,705 (Wine); a `vm.max_map_count` limit would be a ceiling (read in the 2026-11-28 review: `cat /proc/sys/vm/max_map_count` = 1048576, so 16,605 VMAs are far under it; a pool of 10 GiB in 64 KiB pieces is about 168,000 VMAs, also under it) [the earlier guess of 65,530 was wrong]; it would be a ceiling for either method with 64 KiB pieces.
- (a) is 1.6-1.9x cheaper per 64 KiB piece than the (b) map call alone (2.5 vs 4 us) and about 10x cheaper than
  allocate+map (2.5 vs about 20-33 us), and (a) is the only one that gives aliasing (two addresses, one page) validly.
- `VkMemoryAllocateInfo::allocationSize` is capped at `maxMemoryAllocationSize = 0xfffffffc` (4 GiB - 4) per allocation
  [measured, vulkaninfo].

### Can (b) map sub-ranges at scattered addresses, and the same range twice? [measured behaviour, INVALID by spec]

Spec statements [sourced: VkMemoryMapInfo and VkMemoryMapPlacedInfoEXT pages, same host]: `memory must not be currently
host mapped` (VUID-VkMemoryMapInfo-memory-07958); the placed range must not overlap any existing Vulkan mapping
(VUID-VkMemoryMapPlacedInfoEXT-pPlacedAddress-09578). What RADV did anyway with no validation layer:

- b2: a second placed map of the same, still mapped allocation at another address returned success, at the requested
  address, and was a true alias (write 0x9999 through the second address read back through the first).
- b3: a plain `vkMapMemory2` of the already-mapped allocation returned the SECOND address (the driver keeps one map pointer).
- b5: a "sub-range" (offset 64 KiB, size 64 KiB) placed at base+448 KiB returned success and a pointer of
  placed + 64 KiB (= base+512 KiB); the word there was 0xBEEF (true offset 64 KiB) and the word at the placed address
  itself was the offset-0 word. So RADV maps the WHOLE allocation starting at the placed address and returns
  placed + offset; the "range" was ignored.
- b6: offset 0 / size 64 KiB (smaller than the allocation) returned success at base.
- `VK_MEMORY_UNMAP_RESERVE_BIT_EXT` works: after unmap with it, `mmap(MAP_FIXED_NOREPLACE)` at the old address failed
  with EEXIST (range still reserved); after unmap without it, the address was free again. [measured, b4/b8]
- None of b2/b3/b5/b6 may be used in tessera: they are undefined by the spec, and b5 shows the driver ignoring the range (it behaves as if the whole
  allocation were mapped from the placed address; how far it extends was not checked).

### Wine-specific observations [measured]

- Placed mapping and fd mapping both land correctly over `VirtualAlloc`'ed committed memory; afterwards
  `VirtualQuery(area)` reports `state 0x1000 (MEM_COMMIT) protect 0x4 (PAGE_READWRITE) type 0x20000 (MEM_PRIVATE)`, as for the
  earlier C export test. Wine's own view of the pages is unchanged by what Linux put there.
- After each test I put plain anonymous memory back with `mmap(MAP_FIXED|MAP_ANONYMOUS)` before the next test; I did not
  test Wine's own `VirtualFree`/`MEM_DECOMMIT` over live driver mappings (NOTES.md lists that as untested too).
- `Entry::load()` of native `libvulkan.so.1` inside the Wine process worked while no PE-side Vulkan was in use. Using
  winevulkan and the native instance side by side in one process was not tested.

### Verdict for the memory-mapping method

(a) wins on every measured axis (cost, aliasing, one allocation for a pool of up to 4 GiB - 4 (the per-allocation cap measured above: `maxMemoryAllocationSize` = `maxBufferSize` = 0xfffffffc on this device), so a 10 GiB pool needs at least three allocations (review note, 2026-11-28), sub-64 KiB layout freedom).
(b) is only usable for "one allocation = one contiguous range at one address". Its only advantage (no dma-buf export, no
fd handling) does not matter here since the fd path was proven in Wine. Use (a). Keep (b) in mind for a single big
linear arena (one `vkMapMemory2` of the whole allocation at the arena base).

---------------------------------------------------------------------------------------------------------------

## 4. Presentation

Facts established:

- Session: `XDG_SESSION_TYPE=wayland`, `WAYLAND_DISPLAY=<display>`, `DISPLAY=:0` (Xwayland) [measured].
- The prefix's graphics driver in this shell environment: `wine reg query 'HKLM\System\CurrentControlSet\Control\Video' /s`
  -> `GraphicsDriver    REG_SZ    winex11.drv` [measured, one sample, with DISPLAY=:0 set]. So Wine currently talks X11
  (through Xwayland), not `winewayland.drv`. A launcher with `DISPLAY` unset might select the Wayland driver [guess].
- In Wine 11.20 the Vulkan thunk layer lives in `win32u.so` (`dlls/win32u/vulkan.c`), not in `winevulkan.so`
  [sourced: https://github.com/wine-mirror/wine/blob/wine-11.20/dlls/win32u/vulkan.c]. `win32u_vkCreateWin32SurfaceKHR`
  gets or creates a per-HWND `client_surface` and asks the active driver to build the host surface:
  - Wayland: `wayland_vulkan_surface_create` -> `vkCreateWaylandSurfaceKHR(display, wl_surface)` of the window's
    subsurface [sourced: dlls/winewayland.drv/vulkan.c].
  - X11: `X11DRV_vulkan_surface_create` -> `vkCreateXlibSurfaceKHR(gdi_display, window)`
    [sourced: dlls/winex11.drv/vulkan.c].
  - Both drivers map `VK_KHR_external_memory_win32` onto `VK_KHR_external_memory_fd` (and for Wayland also
    semaphore and fence) [sourced: same files], so Windows-side external memory is fd-based underneath.
  - `win32u_vkAcquireNextImageKHR` returns `VK_SUBOPTIMAL_KHR` when the client rect differs from the swapchain extent:
    Wine does resize handling in this layer [sourced: dlls/win32u/vulkan.c].
  - Host handles: every Wine Vulkan object has `host.*` (native handle) and `client.*` (pointer the PE side holds);
    `vulkan_instance_from_handle(client)->host.instance` is the native `VkInstance`
    [sourced: include/wine/vulkan_driver.h]. A unix library could in principle read the native instance, device and
    surface of a winevulkan swapchain from the PE-side handles. That is Wine-internal layout (version-bound), and untested.

### Options

**(i) PE side owns the window and the swapchain through winevulkan; the native renderer shares images.**
- Needs: a Wine-created HWND (the shim can create one; the title does not); winevulkan `VkInstance`/`VkDevice` on the same
  GPU; the native renderer allocates images with exportable memory (`VK_KHR_external_memory_fd` OPAQUE_FD) and the PE
  side imports the matching win32 handle (Wine converts handle <-> fd; the buffer case was proven earlier in
  `wine_export_test.c`, using the server's `d3dkmt_object_open` request to turn the handle back into an fd, so image import
  needs its own test); synchronisation through external semaphores or fences; one copy/blit per frame into the swapchain
  image (the cost is not measured).
- Gets for free: window management, fullscreen, focus, DPI, resize (`VK_SUBOPTIMAL_KHR`), input that Wine already routes to
  the HWND, works the same under winex11 and winewayland.
- Risks: two Vulkan instances in one process; image tiling/modifier compatibility between the instances [guess: same
  driver, so fine]; the extra blit; a stall if semaphore import is slow [unmeasured].
- Variant (i-b): read the native `VkSurfaceKHR` and `VkInstance` out of Wine's objects and create the swapchain
  natively on the HWND's surface. No copy. Depends on Wine 11.20 struct layout and bypasses the win32u resize
  bookkeeping. Untested.

**(ii) The native side opens its own Wayland (or X11) window and swapchain.** *Proven minimal as a plain native program
[measured]:* `experiments/wayland-vk-swapchain/`.
- Exact output:
```
wayland: connected, xdg toplevel configured after 311.02us
device: AMD Radeon RX 6800 (RADV NAVI21)
queue family 0 can present to the Wayland surface: true
present modes [MAILBOX, FIFO, IMMEDIATE]; min/max images 3/0; current extent 4294967295x4294967295; first format R16G16B16A16_SFLOAT
swapchain created: 640x360, 4 images, present mode MAILBOX
presented 120 frames: mean frame interval 0.11 ms, max 1.71 ms (mode MAILBOX); total run 31.84353ms
closed by compositor during the run: false
```
  Not verified: that pixels were visible on screen (no screenshot); the frame loop did not use frame callbacks, so
  0.11 ms is not display pacing.
- Library needed: **raw `wayland-client` 0.31.15 + `wayland-protocols` 0.32.13 (xdg-shell) + `wayland-backend` 0.3.17 with
  feature `client_system`** (to get the `wl_display*` that `vkCreateWaylandSurfaceKHR` needs). 32 crates in the tree
  (`cargo tree`), mostly proc-macro build deps and bitflags/log/rustix. No toolkit. `winit` is at 0.31.0-beta.4 on
  crates.io [measured: cargo search] and was not needed.
- Not tested: doing this from a thread inside the Wine process (it needs no Wine calls, so expected to work [guess]).
  A second `wl_display` connection inside a process that already has Xwayland/winex11 is the normal multi-client case.
- Costs: you own input (keyboard/mouse via `wl_seat`, gamepads via evdev or SDL), cursor, focus, fullscreen, resize,
  HDR/colour (`VK_EXT_swapchain_colorspace`, not tested), and X11-only users need a second path (`VK_KHR_xcb_surface`).
  The PE side still needs some HWND for anything Windows-API-ish the title expects [guess].

**(iii) Headless render + blit through the PE-side swapchain.** The same as (i) with the copy being part of the design:
native renderer writes to an exportable image or linear buffer, PE side copies into the swapchain image with
winevulkan. Needs the same external memory plus synchronisation. It is the lowest-risk way to get pixels on screen with
Wine owning the window, at the price of one copy.

### Recommendation

- **First milestone (offline replay of a captured command stream): no window at all.** Render to an image, read back or
  hash it, compare. Needs only the Vulkan device (question 3 proves it initialises inside Wine and natively).
- **For the game:** start with **(iii)/(i)**: Wine keeps the HWND, input and fullscreen; add the shared-image path as the
  first thing built after replay works, and measure the blit and the semaphore import (both unmeasured today).
  Keep (ii) as the standalone viewer and later optimisation (it is already proven to initialise) and keep (i-b) as the
  zero-copy upgrade if the blit shows up in frame times.

---------------------------------------------------------------------------------------------------------------

## 5. Descriptor model

Source of every number: `vulkaninfo` on this machine, saved as `<scratch>/native-research/vulkaninfo.txt`
(`vulkaninfo` output, 2826 lines, apiVersion 1.4.354, driverInfo Mesa 26.2.5-arch1.1) [measured, one run].

| Feature or limit | Value |
|---|---|
| `VK_EXT_descriptor_buffer` present; `descriptorBuffer` / `descriptorBufferPushDescriptors` / `descriptorBufferCaptureReplay` / `descriptorBufferImageLayoutIgnored` | true / true / true / true |
| `bufferlessPushDescriptors` | true |
| `descriptorBufferOffsetAlignment` | 4 |
| Descriptor sizes (bytes): sampler 16, sampled image 64, storage image 32, combined image-sampler 96, uniform/storage buffer 16, uniform/storage texel buffer 16, input attachment 64, acceleration structure 16 | as listed |
| `maxResourceDescriptorBufferRange`, `maxSamplerDescriptorBufferRange` | 0xffffffff, 0xffffffff |
| `resource/sampler/descriptorBufferAddressSpaceSize` | 0xfffffffc each (4 GiB - 4) |
| `max{Resource,Sampler,}DescriptorBufferBindings` | 32 each |
| `maxEmbeddedImmutableSamplerBindings` / `maxEmbeddedImmutableSamplers` | 32 / 8,388,606 |
| `combinedImageSamplerDescriptorSingleArray` / `allowSamplerImageViewPostSubmitCreation` | true / false |
| `VK_EXT_descriptor_indexing` (core 1.2): `runtimeDescriptorArray`, `descriptorBindingPartiallyBound`, `descriptorBindingVariableDescriptorCount` | true, true, true |
| ...`shader{SampledImage,StorageImage,StorageBuffer,UniformBuffer}ArrayNonUniformIndexing` | true (all four) |
| ...`descriptorBinding{SampledImage,StorageImage,StorageBuffer,UniformBuffer,UniformTexel,StorageTexel}UpdateAfterBind` | true |
| `maxUpdateAfterBindDescriptorsInAllPools` | 67,108,863 |
| `maxPerStageDescriptorUpdateAfterBind{Samplers,UniformBuffers,StorageBuffers,SampledImages,StorageImages}` / `maxPerStageUpdateAfterBindResources` | 8,388,606 each |
| `maxDescriptorSetUpdateAfterBind{Samplers,SampledImages,StorageImages,StorageBuffers}` | 8,388,606 each; dynamic uniform/storage buffers 16 / 8 |
| `maxPerSetDescriptors` (maintenance3) / `maxBoundDescriptorSets` | 22,369,621 / 32 |
| `maxSamplerAllocationCount` | 65,536 |
| `nullDescriptor` (robustness2) | true |
| `VK_EXT_mesh_shader`: `taskShader`, `meshShader`, `multiviewMeshShader`; `maxMeshWorkGroupInvocations` / `maxMeshOutputVertices` / `maxMeshOutputPrimitives` / `maxTaskWorkGroupInvocations` | true, true, true; 256 / 256 / 256 / 1024 |
| `VK_KHR_ray_query` `rayQuery`; `VK_KHR_acceleration_structure` `accelerationStructure`; `VK_KHR_ray_tracing_pipeline` | true; true; true (`maxPrimitiveCount` 536,870,911) |
| `sparseBinding`, `sparseResidencyBuffer`, `sparseResidencyImage2D`, `sparseResidencyImage3D`, `sparseResidencyAliased` | true (all) |
| `sparseResidency2/4/8/16Samples` | false |
| `sparseAddressSpaceSize`; `shaderResourceResidency`, `shaderResourceMinLod`; `residencyStandard2DBlockShape` | 0x800000000000 (128 TiB); true, true; true |
| `VK_EXT_external_memory_host`; `minImportedHostPointerAlignment` | present; 0x1000 |
| `VK_EXT_map_memory_placed` / `VK_KHR_map_memory2` | present / present (see question 3) |
| `bufferDeviceAddress`, `timelineSemaphore`, `synchronization2`, `dynamicRendering`, `shaderInt64`, `shaderInt16`, `shaderFloat16`, `drawIndirectCount`, `multiDrawIndirect` | true (all) |
| `maxMemoryAllocationSize`, `maxBufferSize`, `maxStorageBufferRange` | 0xfffffffc, 0xfffffffc, 4294967295 |
| Memory heaps | 0: 15.63 GiB system (budget 15.50), 1: 15.98 GiB device-local (budget 13.92 GiB) |

### Recommendation: the title's 32-bit handle indexes one big host descriptor array

Ranking, with the reasoning (the reasoning is design argument, not measured; no performance comparison of the two was run):

1. **`VK_EXT_descriptor_buffer` with ONE big resource descriptor buffer and ONE sampler descriptor buffer, bound once per
   frame, indexed in shaders by the title's handle.** Why: the console model is "memory that holds descriptors, copied with
   memcpy". Descriptor buffer is the same model on the host: a descriptor is a fixed-size blob in a buffer, copying
   one is a `memcpy` of 16-96 bytes on the CPU or a buffer copy on the GPU, and no `vkUpdateDescriptorSets` call per
   descriptor. The 32-bit handle becomes `handle * stride` (or an index into a per-type array) with no translation table
   if the host slot index equals the title's slot index. The limits are far beyond need (4 GiB address space, 8.4M per
   stage). `bufferlessPushDescriptors` is a small extra for the rare root-descriptor case.
   Cost to be honest about: a blob is made by `vkGetDescriptorEXT` from a live view/sampler/buffer address, so some CPU
   step must turn what the title wrote into a host descriptor. On the console the title writes raw hardware descriptor
   bytes (no API call), so the translation step is needed in every approach: on first use or on a watch-triggered change,
   decode the console descriptor, find or create the host image view or buffer address, and write the host blob into the
   slot. Whether the console's own GFX10 buffer descriptors (16 B here, the same size as RADV's 16 B) could be copied through
   unchanged on this RDNA2 host is a [guess] and would also need the GPU addresses rewritten; unverified.
2. **Fallback / first implementation if descriptor buffer is awkward in the SPIR-V path: `VK_EXT_descriptor_indexing` (core
   1.2) with one `UPDATE_AFTER_BIND | PARTIALLY_BOUND | VARIABLE_DESCRIPTOR_COUNT` set** holding a runtime array of sampled
   images (and one each for storage images, texel buffers, samplers), sized up to the limits above (8.4M per stage is
   plenty). Writes go through `vkUpdateDescriptorSets` from the single thread that owns the heap mirror. Every driver with
   Vulkan 1.2 has it, so it is the portability fallback.
3. Not recommended: per-draw descriptor sets rebuilt from the title's tables (the console has none; it would turn every heap
   copy into allocation and update traffic).

What would prove this wrong: a measurement where `vkGetDescriptorEXT` + memcpy of the descriptors a typical frame touches
costs more CPU than `vkUpdateDescriptorSets` of the same descriptors on the target drivers, or a driver without
`VK_EXT_descriptor_buffer` among supported targets. Neither was measured.

Other findings usable now: mesh shaders and ray queries are present (title mesh and DXR paths are reachable); sparse
binding/residency exist with `sparseResidencyAliased` (PRT-style tiled resources are reachable, 2-16x MSAA sparse is not);
`VK_EXT_external_memory_host` exists with 4 KiB alignment, so importing already-mapped host pages as Vulkan memory is a
further option that I did NOT test (it would put title memory in system memory type E only).

---------------------------------------------------------------------------------------------------------------

## 6. Rust crates (versions from `cargo search <name> --limit 1`, 2026-11-28)

| Need | Pick | Version | Why |
|---|---|---|---|
| Vulkan | **ash** | 0.38.0 (+1.3.281 headers, released 2024-04-01) | Thin 1:1 bindings; raw function-pointer tables (`.fp()`), `push_next` for any extension struct, no hidden state. Proven here: `khr::map_memory2::Device`, `khr::external_memory_fd::Device`, `vk::MemoryMapPlacedInfoEXT`, descriptor-buffer structs exist [measured: all compiled and ran]. Ash master already says `0.38.0+1.4.352` in its `Cargo.toml` [sourced: github.com/ash-rs/ash], so pin a git commit if a Vulkan 1.4-era extension is needed. |
| (alternative) | vulkanalia | 0.35.0 (2026-02-15) | Same style, bindings newer than ash's release (its CHANGELOG lists Vulkan-Docs 1.4.349 as unreleased 0.36) [sourced: github.com/KyleMayes/vulkanalia]. Not tried here; swap in only if ash 0.38 lacks a needed extension. |
| (rejected) | wgpu-hal | 30.0.2 | It is an abstraction over several backends and exposes only what wgpu needs; descriptor buffer, placed mapping and dma-buf export are not what its API is built for [guess: its extension surface was not inspected]. We need raw extension access, so a backend-neutral layer is the wrong tool. |
| Syscalls: mmap, futex, gettid | **libc** | 0.2.x (0.2.191 is what Cargo resolved here; `cargo search` prints `1.0.0-alpha.5`, an alpha, avoid) | Used and working in the experiments (`mmap` with `MAP_FIXED`, `MAP_FIXED_NOREPLACE`, `syscall`). `rustix` 1.1.6 is the safe alternative (raw-syscall backend, no libc state) but was not exercised in a Wine unix library here. |
| SPSC ring | **own 60-line `#[repr(C)]` ring in a shared `tessera-abi` crate** | - | The ring lives in memory the PE shim writes and the renderer reads; a layout both sides agree on (head/tail on separate cache lines, 64 B records, as measured) is simpler than a crate whose type owns its allocation. `rtrb` 0.4.1 is the crate to use for queues purely inside the native side (alternative `ringbuf` 0.6.0). |
| Logging | **tracing** | 0.1.44 (+ `tracing-subscriber` 0.3.23 in the CLI/replay tool only) | Structured spans for per-frame timelines. In the unix library `println!` also works [measured]. |
| Errors | **thiserror** 2.0.21 in library crates, **anyhow** 1.0.105 in the CLI/tools | | Standard split; no more needed. |
| Test / bench | built-in `#[test]`; **divan** 0.1.21 for benches | | Divan is lighter than criterion 0.8.2 (the alternative); not yet used in this repo. |

Keep out until needed: winit (heavy; question 4 shows raw wayland-client is enough), gpu-allocator (the memory model here is
custom), bytemuck (add when record structs need safe casts).

---------------------------------------------------------------------------------------------------------------

## What this means for tessera

**Call hand-off: record, then cross the boundary once per batch.**
A unix call is about 7 ns and one ring record about 30-43 ns (question 2), so neither the call nor the ring is the
bottleneck; what matters is not doing either per D3D call. The shim appends records to a per-thread/command-list buffer
(plain stores), and does ONE unix call (or one ring push of a pointer) at `ExecuteCommandLists`, `Present`, fence
signal/wait and similar points. The renderer owns worker threads (proven to run alongside PE threads); the PE side wakes
a sleeping worker only when its flag says so, and the frame path must not depend on wake latency (6 us to 52 us mean,
ms-scale tail in my two runs). Keep a plain unix call as the synchronous path for things that need an answer (resource
creation, queries, fences).

**Memory mapping: method (a), export dma-buf fd and `mmap(MAP_FIXED)` per 64 KiB piece (about 2.4-2.7 us each, native and
in Wine), allocations up to 4 GiB - 4 each.** It is the only method that gives aliasing and arbitrary piece placement.
(b) `VK_EXT_map_memory_placed` has `memoryMapRangePlaced = false` here: valid use maps one whole allocation at one address
only, and 64 KiB pieces would cost 12-29 us allocation + 4 us map each; RADV's behaviour for out-of-spec calls (second map,
sub-range) is "whole allocation at the placed address", which must not be relied on. Use (b) only for a single contiguous
arena. Reserve address space on the PE side with `VirtualAlloc`, map from the unix library, restore anonymous memory
before `VirtualFree`.

**Presentation: milestone 1 has no window (offline replay, render to image, compare/hash).**
For the game, Wine keeps the HWND and winevulkan owns the swapchain; the native renderer renders to exportable images and
the PE side copies them into the swapchain ((iii)/(i)); measure the blit and semaphore import first. A native Wayland
window (ii) is proven to initialise with raw `wayland-client` + `wayland-protocols` + `wayland-backend` (no toolkit) and is
the option for a standalone viewer, but it makes tessera own input, focus and resize. Zero-copy via Wine's native surface
handles (i-b) is a later, version-bound upgrade.

**Descriptor model: `VK_EXT_descriptor_buffer`, one resource and one sampler descriptor buffer bound once, the title's
32-bit handle used as the slot index; `descriptor_indexing` (update-after-bind, partially bound, variable count) as the fallback.**
All required features are present on this device with limits (4 GiB buffer address space, 8.4 M per-stage descriptors)
far above need. The real work is decoding the console descriptors the title writes without any API call into host
descriptors, in either model. Mesh shader, ray query, sparse (not multisampled) are all available.

**Crates: ash 0.38.0 (git pin only if a newer extension is needed), libc 0.2, a hand-written repr(C) SPSC ring in a shared
ABI crate (rtrb 0.4.1 for native-only queues), tracing 0.1.44, thiserror 2.0.21 + anyhow 1.0.105, built-in tests + divan 0.1.21.**

**Open items before the design is final (all unmeasured):**
1. A Rust PE shim needs a toolchain decision (rustup in $HOME, or nightly `-Zbuild-std`, or C for the first shim).
2. Image export/import between native Vulkan and winevulkan, and the cost of the extra copy per frame.
3. Whether Wine's own `VirtualFree`/decommit/`MEM_RESET` behave over live dma-buf mappings.
4. Wake latency of a sleeping consumer: two runs gave 6 us and 52 us means; find the cause before relying on either.
5. Raw console descriptor decoding cost versus `vkGetDescriptorEXT` + memcpy (the thing that would prove the descriptor
   recommendation wrong).
