# 15. Plan for M4, the game on tessera (2026-11-28)

Written by a planning agent that read both trees and wrote nothing; condensed here by the coordinator.
Labels: **[code path:line]** read in code, **[doc]** taken from a tessera doc and not re-checked, **[guess]**.
`V/` is `<clones>/<private-tree>/crates`.

## Decision proposed: vendor now, with a facade

A "transition" (the old tree with tessera underneath) needs the same edits as vendoring: the HLE reaches
`victory-gpu` at about 60 sites and its memory machinery is driven by the xmem notices [doc research/03].
So: copy `victory-core, -pe, -pipeline, -game, -loader, -hle, apps/victory` verbatim into `vendor/`, and add a
facade crate with the package name `victory-gpu` that re-exports `tessera-shim` and stubs about 25 symbols.
The HLE sources then stay byte-identical except `xmem.rs` and `d3d12x.rs:14-26`. Not yet decided by the user.

## Seams

- Entry: `V/victory-hle/src/modules/d3d12x.rs:14-26` (six exports at `:99-134`); the shim exports the same six
  [code `crates/tessera-shim/src/lib.rs:17-24`].
- Other uses of victory-gpu in the HLE: `host.rs:85,87,95`, `lib.rs:17-34`, `modules/files.rs:538,573`,
  `modules/dstorage.rs:785,1354,1583,1603,1612,1614`, `modules/lifecycle.rs:382`, `modules/xsystem.rs:110,142`,
  about 20 `title_memory_*` notices in `xmem.rs`.
- Gap in the shim: no `SetFrameIntervalX` / `ScheduleFrameEventX` / `WaitFrameEventX` / `GetFrameStatisticsX`
  (device 0x270-0x288); port from `V/victory-gpu/src/frame.rs:73,101,160,302`.
- Unix-call boundary: 10 entries, ABI 2, one mutex over all [code `crates/tessera-proto/src/native.rs:15-42`,
  `crates/tessera-native/src/lib.rs:12-13`]; the renderer behind it only counts records
  [code `crates/tessera-render/src/lib.rs:72-103`]; the shim's `UnixLibrary` backend returns `NotConnected`
  [code `crates/tessera-shim/src/backend.rs:69-75`].
- Presentation: the old path makes a DXGI swapchain on the title's window
  [code `V/victory-gpu/src/host.rs:9946-10012`]; tessera's options are in architecture 6.6, neither proven
  inside Wine.

## Memory

| Path | On tessera |
|---|---|
| `XMemAllocatePhysicalPages` / `Free` [code xmem.rs:635, 713] | `pool_alloc` / `pool_free`, class S |
| `XMemMapPhysicalPages(Scatter)` [code :1189, :1250] | `pool_map` / `pool_unmap`; needs a batched entry |
| aliases from CopyPageMappingsBatchX [code :1293, :1317] | `pool_map` of the same page |
| `XMemVirtualAlloc` reserve and commit (includes the 1,172 MB block) [code :75-185] | reservation stays in Wine, pool pieces over it; pieces over reserve-only ranges are UNMEASURED |
| `XMemAlloc` default path [code :320-352] | needs a pool sub-allocator |
| committed resources, heaps | the shim uses process-local memory today [code `crates/tessera-shim/src/resources.rs:267, 322`] |

Hazards: decommit and release destroy pieces and only `VirtualFree` is overridden [code xmem.rs:2007]; a read
into a no-access page fails silently and the title retries forever [code files.rs:524-529]; the blocks at
`0x141800000` and `0x1005e0000` hold the bottom-of-pipe counters [doc research/13]; the live pool size is not
known from the trace; `vm.max_map_count`.

## What live needs beyond replay

Deferred destruction of objects; shader deduplication before 84,246 pipeline definitions cross; an on-disk
`VkPipelineCache` (both create calls pass a null cache today [code `crates/tessera-render/src/pipelines.rs:703,
855`]); fences and a Windows-side pump thread (`Wait` holds nothing today [code
`crates/tessera-shim/src/queue.rs:321`]); memory waits (replay ignores `Wait64BitValueX`; the old code cuts
lists and holds the queue [code `V/victory-gpu/src/list.rs:301-344`]); queries; multi-threaded translation;
frame pacing; containment of a lost device.

## Steps

| # | Goal | Done when | Sessions (guess) | User run |
|---|---|---|---|---|
| 1 | Vendor loader, HLE, app, facade; build | `tools/build-windows.sh` builds `victory.exe`; policy clean | 2 | no |
| 2 | Shim boot gaps: frame events, facade stubs | shim tests and Wine self-test pass | 1 | no |
| 3 | **Early proof**: title boots on the shim, null backend, VIctory's own memory | log shows device creation and presents > 0 | 1 | yes |
| 4 | Wine experiments: pieces over reserve-only ranges, 10 GiB in Wine, pump thread, swapchain from the `.so` | each prints `RESULT: PASS`; a coloured window | 2 | picture |
| 5 | ABI 3, `UnixLibrary` backend, per-entry locks | record counts equal on both sides | 2 | no |
| 6 | xmem on the pool | ported xmem tests pass in Wine | 4 | no |
| 6b | Boot on pool memory, null renderer | 0 map failures, presents > 0 | 0.5 | yes |
| 7 | Engine driven by batches, shared by replay and native | replay of frame 1 still 9,381 of 9,386 | 3 | no |
| 8 | Present with a clear colour | a window shows the colour | 2 | yes |
| 9 | Live semantics: release, fences, waits, queries | synthetic scenes with those records pass | 4 | no |
| 10 | Pipeline warm-up and cache | build time of the 1,506 states cold and warm | 2 | no |
| 11 | Containment: preflight per submission, clamp, clean exit on loss | an injected bad batch is refused | 2 | no |
| 12 | First real frame | picture of the title's first screen | 2 | yes |
| 13 | Checkpoint spot | picture at the spot | 3-6 | yes, several |

Total 28 to 31 sessions [guess]; the roadmap's earlier guess was 8 to 15. Steps 1, 2, 4, 7 and 10 can run in
parallel.

## Risks, ranked

1. A GPU hang resets the desktop: step 11 before step 12, first live frames with indirect draws off.
2. Pieces do not hold over reserve-only ranges, or the title frees by an uncaught route (step 4 shows it).
3. The title stalls on a wait.
4. Step 3 does not reach a present with the null backend (the unfilled-slot log names the method).
5. No window from inside Wine.
6. Memory pressure (31 GiB machine).
7. Pipeline hitches or missing draws.

## Shared title memory implementation plan (2026-11-29)

Steps 4, 6, and 6b above were written before the live renderer and the pacing runs. This section
defines their remaining work. The goal is to give the title and the renderer the same backing
pages for GPU-visible buffers. The null renderer averaged 15.6 presents/s with both pacing bypasses,
and the first live run spent 167–260 ms/frame staging copies of title memory. Both costs need work
to reach the user's 30 FPS target. The live figure comes from an early run with incomplete rendering.
[Frame ledger](28-frame-brake.md#10-run-c-title-no-limit-2026-11-29) · [Live measurements](../STATE.md#what-exists-and-works-measured-unless-marked)

### Research findings

**Bottom-of-pipe writes.** The shim calls `WriteProcessMemory` with its own process handle for
each 4- or 8-byte store. Upstream Wine 11.20 queries the destination in `WriteProcessMemory`, then
sends `NtWriteVirtualMemory` through wineserver even for the current process. That route can
explain the measured elapsed time. The local Wine build and contention inside the game still
need measurement. Calling `NtWriteVirtualMemory` directly would retain the server call in the
upstream implementation. A native same-process `process_vm_writev` call is a useful benchmark
candidate. Linux permits short transfers and gives no atomicity guarantee, so it cannot be
assumed to preserve synchronization stores. The existing renderer uses the read counterpart
in `world.rs::SelfMemory`. A protected native-width store to a known writable allocation is
the other candidate. It needs verified lifetime, ordering and fault behavior before use.
[Wine 11.20 kernelbase](https://github.com/wine-mirror/wine/blob/wine-11.20/dlls/kernelbase/memory.c#L564)
· [Wine 11.20 ntdll](https://github.com/wine-mirror/wine/blob/wine-11.20/dlls/ntdll/unix/virtual.c#L5931)
· [Linux process memory calls](https://man7.org/linux/man-pages/man2/process_vm_readv.2.html)

**Memory ownership.** A Vulkan-backed pool with 64 KiB mappings remains the best fit for
physical pages and aliases. The Wine test proved two-way CPU/GPU visibility across 4,096 shuffled
pages and an alias. The native scale test reached 10 GiB in cached system memory. Wine decommit
and release replaced the CPU mappings while the GPU retained its bindings. The tested
`UNMAP_FORGET` path can drop the pool's mappings without overwriting Wine's new mappings.
The live integration needs to serialize that bookkeeping with CPU use and GPU retirement.
Record reservation extents because plain `MEM_RELEASE` has a zero size. Test reserve-only and
placeholder cases through the actual HLE entry points. Linux `MAP_FIXED` is usable only inside
an extent the caller owns, and Linux counts each mapping region toward `vm.max_map_count`.
Keep the initial heap in cached system memory. The scale run did not measure pressure with
10 GiB resident alongside the game.
[Wine mapping tests](../../crates/tessera-native/tests/wine/README.md#measured-results-run-of-2026-11-28-pool_testexe)
· [Native scale test](../../experiments/pool-scale/README.md#what-this-means)
· [Windows VirtualFree](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-virtualfree)
· [Linux mmap](https://man7.org/linux/man-pages/man2/mmap.2.html)
· [Linux mapping limits](https://docs.kernel.org/admin-guide/sysctl/vm.html#max-map-count)

**Address space and Vulkan setup.** Keep one backing pool and one Vulkan device for a process.
The native `POOL_CREATE` test path owns its own pool. The live renderer separately creates a
device and pool in `live.rs::make_core` and `World::new_live`. Give the renderer the pool that
served xmem before graphics device creation. The title CPU address still needs translation to
a Vulkan buffer offset or device address. On inspection, `Mirror::create` omits the external
handle declaration even though `Pool::create_chunk` exports DMA-BUF. Vulkan
`VUID-VkSparseMemoryBind-memory-02730` requires a matching handle type. The mirror also lacks
shader device address usage even though `World::make` queries its address. Query the exact
external-buffer flags and usage, confirm export and memory-type compatibility, and enable
device-address features and allocation flags where the address path needs them. If a valid
exportable sparse buffer configuration is unavailable, use the existing contiguous pool chunk
buffers and stage only unsupported spans until the sparse path is available.
[External buffer capability query](https://docs.vulkan.org/refpages/latest/refpages/source/vkGetPhysicalDeviceExternalBufferProperties.html)
· [Vulkan sparse binding requirements](https://docs.vulkan.org/spec/latest/chapters/sparsemem.html#VUID-VkSparseMemoryBind-memory-02730)
· [Vulkan buffer device address requirements](https://docs.vulkan.org/spec/latest/chapters/resources.html#VUID-VkBufferDeviceAddressInfo-buffer-02601)

**Visibility, ordering, and cost.** A mapped address gives access to the backing bytes. For
each affected range, order previous GPU use before a sparse rebind, and the rebind before the
next use. Keep pages and bind semaphores alive until their last submission retires. DMA-BUF's
CPU access protocol handles cache coherency separately from GPU completion. Verify the chosen
exporter and memory type with repeated CPU-to-GPU and GPU-to-CPU transitions, including the
handoffs used by Wine file and storage writes. If a range needs cache management that the
title's arbitrary CPU access cannot provide, use a coherent memory path or stage that range.
Reject an unresolved range before use even if the old sparse binding still exists.
On the 10 GiB scattered test, first-touch binding of around 512 pages took roughly
75 ms versus around 0.2 ms on the next use. The live cold-page distribution will determine how
much lazy binding, adjacent-run merging and staging of eligible reads help. Keep CPU-readable
counters and descriptors in cached system memory. Test device-local placement later for measured
GPU bandwidth limits.
[Vulkan sparse queue synchronization](https://docs.vulkan.org/refpages/latest/refpages/source/vkQueueBindSparse.html)
· [Linux DMA-BUF CPU access](https://docs.kernel.org/driver-api/dma-buf.html#cpu-access-to-dma-buffer-objects)
· [Scattered binding measurements](../../experiments/sparse-queue/README.md#4-laziness-implemented-mirroroptionslazy)
· [Memory placement measurements](../architecture.md#52-two-classes-of-page)

### Delivery order and checks

1. **Measure and shorten the writes.** Extend `tessera-shim/src/ledger.rs` and the fixed run
   summary to report bottom-of-pipe stores and page mapping separately on the presenting thread
   and across threads. The ledger already holds the presenting thread's category totals.
   Use the installed Wine build in a standalone benchmark with the game's observed write
   widths and writes per batch. Compare the baseline with the two candidate paths above, both
   idle and with a second thread churning unrelated mappings. Report median and tail latency,
   exact failures, and visibility to a polling reader. Test aligned values, cross-boundary
   writes, read-only and unmapped targets, and remaps. In `queue.rs`, keep the existing
   store as fallback when destination ownership, alignment, or fault behavior is uncertain.
   Reuse the same store path for immediate and deferred completion and keep the batch's
   timestamp resolution and write ordering. A matched null run measures the gain. If the
   store barely contributes to the presenting thread's delay, prioritize the measured mapping
   cost next.

2. **Validate the pool and address ownership.** Extend the Wine pool test through reserve,
   commit, protect, partial decommit, release, address reuse and concurrent mapping. Prove
   aliasing, GPU round trips and retirement separately in a small validated Vulkan test.
   Fix the sparse buffer declaration and device address configuration in
   `tessera-pool/src/{gpu,mirror,lib}.rs` and the renderer's device setup. Check device support
   for the actual usage flags, alignment, allocatable memory types and dedicated-allocation
   restrictions. Record memory usage and VMA count during scale tests. Exit checks are exact
   data round trips, consistent CPU/GPU mapping state after failures, and zero validation
   errors on these paths.

3. **Bring up xmem on the shared pool with the null renderer.** Initialize the pool before
   the first routed xmem allocation. Reuse the facade and native entry points. Add scatter
   batching only where the current contiguous API is insufficient. Keep title page numbers
   opaque and preserve the HLE's allocation return values, alignment and existing views after
   a physical page number is freed. Route physical allocation/free, contiguous and scatter
   map/unmap, `CopyPageMappingsBatchX` aliases and DirectStorage's `write_physical` through the
   same backing identity. Begin with 64 KiB physical pages. Inventory graphics virtual commits,
   heaps and allocator uploads and keep individual unsupported ranges on the existing path
   until their semantics are understood, including 4 KiB allocation classes. Select the
   backing mode before a range is exposed. Route releases using owned reservation extents
   and serialize successful Wine operations with bookkeeping. Handle failed
   operations explicitly. `Pool::map_pages` can map a prefix before it fails, so its result
   alone does not provide transaction semantics. Test prevalidation, partial failure recovery
   and ordering when an alias refers to a destination changed earlier in its batch. Pass the
   existing xmem tests under Wine, then boot and stream the copied checkpoint on the pool
   without rendering. Record failed maps, missing backing, shmem/VRAM usage and remap time.

4. **Attach the renderer to that pool.** Add a shared-pool path in `tessera-render/src/world.rs`
   and `live.rs`. Resolve title ranges against published pool mappings. Consume map changes once
   at the owner and pass ordered visibility to the renderer. Do not apply the same alias operation
   again from a command record. Start with a simple submission-serial rule for conflicting
   remaps and delayed page reuse. Queue needed binds in batches and wait for them before
   graphics/compute uses the ranges. Test remaps against in-flight draws, stale descriptors,
   and GPU-written buffers observed by the title. Only bypass per-submit copying for verified
   shared ranges. Count fallback bytes, cold pages, bind execution and wait time. Retain the
   existing copy configuration for comparison. Scratch staging is for eligible read inputs.
   Writable or aliased ranges need shared backing or explicit copy-back that preserves visibility
   and ordering. Keep unsupported operations visible in counters.

5. **Measure at the checkpoint.** Compare legacy and shared memory with the same save, position,
   settings and similar draw/dispatch counts. Record CPU frame time, presenting-thread costs,
   fault counts, retained and copied bytes, and GPU time for the workloads submitted. The
   frame budget is 33.3 ms. Use steady-state presents/s and report tail times through streaming
   so an average cannot hide the new cost. The final acceptance is sustained 30 FPS during
   actual play at the user's acceptable quality, with MangoHud. Keep the existing GPU run
   order and approval conditions in `docs/STATE.md`.

Write and pool tests can start now. The null-renderer pool test can help reach the 30 FPS
milestone if it reduces mapping time. A live GPU run with the shared path depends on the
existing replay safety checks. The pacing measurements establish the current shortfall.
The critical-path benefit from faster writes and the GPU bandwidth of live shared pages
remain open.
