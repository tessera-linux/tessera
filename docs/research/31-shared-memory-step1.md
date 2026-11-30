# 31. Shared title memory, step 1: declarations, extents, ownership (2026-11-29)

Step 1 of "Shared title memory implementation plan (2026-11-29)" in `15-m4-plan.md`: validate reservation and
sparse binding semantics in isolation. Written by an agent that had no GPU use and, after the build step below, no
working shell (see section 7). Labels: **[code file:line]** read in code (lines of the tree as it stood before this
step's edits unless marked "now"), **[guess]**, **[unmeasured]**. Nothing in this note was measured on the card.

## 1. Defects and gaps confirmed by reading

| # | Defect | Where (before the edit) | Status now |
|---|---|---|---|
| 1 | The sparse mirror was created without `VkExternalMemoryBufferCreateInfo`, while the memory bound into it is allocated with `VkExportMemoryAllocateInfo` (dma-buf). `VUID-VkSparseMemoryBind-memory-02730` asks for a matching handle type on the buffer. | mirror.rs:117-122 (buffer create) against lib.rs:`create_chunk` export info (about :437-445) [code] | Fixed: the mirror declares `DMA_BUF_EXT` (`Mirror::create`). |
| 2 | No query of what the driver offers. Nothing asked `vkGetPhysicalDeviceExternalBufferProperties` for the plain chunk buffers or the sparse mirror. | whole pool crate [code] | Added `Gpu::external_buffer_support` and `judge_external`; the mirror is refused (pool without mirror) when the sparse configuration is not exportable or needs a dedicated allocation. |
| 3 | The mirror and the chunk buffers had no `SHADER_DEVICE_ADDRESS` usage, while `World::make` asks the mirror's address. | lib.rs:51-60 `BUFFER_USAGE`; world.rs:395-398 (the `// shortcut:` comment says so) [code] | Fixed: `tessera_pool::buffer_usage(&Gpu)` adds the bit when the device has the feature. |
| 4 | Chunk memory was allocated without `VkMemoryAllocateFlagsInfo{DEVICE_ADDRESS}`. `VUID-vkBindBufferMemory-bufferDeviceAddress-03339` (and the same need for sparse binds of that memory) [sourced: Vulkan spec] | lib.rs `create_chunk` allocate info [code] | Fixed: the flag is added when the feature is on. |
| 5 | The pool's own device (`Gpu::new`) did not enable `bufferDeviceAddress` at all, so on a pool-owned device (the native `POOL_CREATE` path, every pool test) a device address query was invalid. The renderer's device (`create_shared_gpu_with`) does enable it (device.rs:242-243, all supported features). | gpu.rs:136-142 [code] | Fixed: `Gpu::new` enables it when supported and records `Gpu::buffer_device_address`. The renderer's mirror struct in device.rs gained the same field (the `adopt` layout trick, device.rs:27-46, would otherwise fail its size check). |
| 6 | Dedicated-only exports were not handled: no `VkMemoryDedicatedAllocateInfo` and no check. Memory that must be dedicated cannot be bound to a second (sparse) buffer. | `create_chunk` [code] | Handled: `create_chunk` adds the dedicated info when the plain buffer's query says `DEDICATED_ONLY`; such a pool gets no mirror (fallback). |
| 7 | **Two pools.** Native `POOL_CREATE` builds `Pool::new(&config)` on a device of its own (`Gpu::new`) with default (eager) mirror options (tessera-native lib.rs:96-122, `Pool::new` at :113). The live renderer builds a different device (`create_shared_gpu_with`, live.rs:463) and a different pool (`World::new_live`, live.rs:473; world.rs:385-412) with `MirrorOptions::recommended()` (world.rs:392). Nothing links them. | [code] | NOT fixed: ownership design in section 3. |
| 8 | Reservation extents are not recorded anywhere on the pool side. `VirtualFree(p, 0, MEM_RELEASE)` reaches the facade as `title_memory_freed(at, 0)` (xmem.rs:1992-1998 `title_virtual_free`; facade memory_notices.rs "len 0 is the whole reservation"), and the one consumer, `bop_cache::title_memory_changed`, treats len 0 specially for itself. The pool crate cannot turn that into the slots to forget. | [code] | Added `tessera_pool::extents::Extents` (CPU only): `reserve`, `release(base, 0)`, `commit`, `decommit`, `split`, `show`, `unshow`, each returning the stretches the pool must forget. Not yet wired to anything. |
| 9 | A rebind is not ordered after earlier submissions that used the slot. `Mirror::send` waits only on the previous flush's semaphore (mirror.rs:236) and the `take_wait` shortcut says so (mirror.rs:267-270). `skip_unbinds` and "a stale bind is harmless until the pool page is reused" (architecture 5.3) only cover the case where the page is not reused while in flight. | [code] | NOT fixed: needs a submission-serial rule (section 4, step B). The ignored test `rebinding_a_slot_retired_and_in_flight` reports what one run shows. |
| 10 | `Pool::map_pages` can map a prefix and then fail (lib.rs doc: "the slots before it stay mapped"), so a failed scatter leaves partial state. No batched native entry exists (`pool_map` takes one contiguous run or one page list, tessera-native lib.rs:140-172). | [code] | NOT fixed: step A below (prevalidation and a batch entry). |
| 11 | Only the HLE's own `XMemVirtualAlloc` and its `VirtualFree` override are noticed. A title `VirtualAlloc` that does not go through the console calls would not be in the extent record. | xmem.rs:75-190 notices at :172, :175; `VirtualFree` export :2008 [code] | Open: [unmeasured] whether the title makes such calls. Count them in step A. |
| 12 | The HLE moves page identity through Windows sections, not through anything the pool knows: `MapViewOfFile3` of `slice.section.handle` at `slice.index * PAGE` (xmem.rs:1750-1760). A pool page can only overlay a view if the facade keys it by (section, index), the pair `title_memory_view` passes (xmem.rs:1578, :1725). | [code] | Design in section 3. |

## 2. What changed in code (this step)

- `crates/tessera-pool/src/gpu.rs`: `Gpu::buffer_device_address` (feature enabled in `Gpu::new` through
  `PhysicalDeviceVulkan12Features`), `Gpu::external_buffer_support`, `ExternalSupport`, `judge_external` (with a unit
  test on made-up driver answers).
- `crates/tessera-pool/src/mirror.rs`: the sparse buffer declares the dma-buf handle type; the creation is refused with
  `PoolError::MirrorNotShareable` when the query says it cannot share exported memory.
- `crates/tessera-pool/src/lib.rs`: `buffer_usage`, device-address allocation flag, dedicated allocation when
  required, `PoolError::{MirrorNotShareable, NotExportable}`, `Pool::mirror_fallback()`. A pool whose mirror is not
  offered is made without a mirror (the plain chunk buffers and `resolve` stay); the reason is kept.
- `crates/tessera-pool/src/extents.rs`: new, CPU only, with unit tests.
- `crates/tessera-pool/tests/shared_memory.rs`: seven ignored Vulkan tests (section 5 of the report lists commands).
- `crates/tessera-render/src/device.rs`: mirror struct field and its layout test; `world.rs`: the shortcut is gone;
  `World::make` now returns an error text (not a silent invalid call) when the pool has no mirror.
- Behaviour of the replay path is unchanged apart from the declarations. **Risk [guess]:** if RADV reports a
  sparse dma-buf buffer as not exportable, the replay now stops at `World::make` where it used to work outside
  the specification. The first ignored test prints the answer.

## 3. Single-pool ownership for the live title

### 3.1 Who creates the pool, and when

**Rule:** one `Gpu`, one `Pool`, owned by `tessera-native`'s state (`Native.pool`, lib.rs:`init` at :84-96), made before
the first routed xmem allocation and before `live_init`. Today `pool_create` uses `Pool::new` (own device) and
`live_init` makes another (section 1, row 7).

Concretely **[design, not built]**:

1. `pool_create` (called by the facade bridge below, once, from the shim's init path after the HLE has
   reserved its first range) calls `tessera_render::device::create_shared_gpu_with` (the renderer's device: all
   features, descriptor buffer, mutable descriptor type; `surface` option from the window mode) and then
   `Pool::with_gpu_options(gpu, cfg, &MirrorOptions::recommended())`. `tessera-native` already depends on
   `tessera-render` (it builds `Renderer::new(&pool)` at :115).
2. `live_init` takes `Arc<Pool>` from the state instead of calling `make_core`'s `create_shared_gpu_with` and
   `World::new_live` (live.rs:463, :473). A new `World::with_pool(pool, plan, title_base, span, src)` skips the pool
   construction in `make` (world.rs:385-412) and keeps `mirror_bda`.
3. The pool's size comes from the plan, not from the trace (`PoolPlan`, 4.5 GiB default today, live.rs:51); the mirror
   covers the title's range as `title_range` already derives it (`title_memory_high_water`, memory_notices.rs:29-35).
   Because the high-water mark grows, the mirror span must be chosen at creation from a fixed bound (the
   title's 47-bit window is 2^47 bytes, which the sparse buffer can hold: measured creation up to 16 TiB in
   `experiments/sparse-mirror`, architecture 5.3). **[guess]:** use 2^40 (the HLE keeps title memory below it,
   xmem.rs:66-73, `address_range`), so nothing the HLE places is outside the mirror.

### 3.2 How the HLE's xmem entry points reach the pool

The vendored HLE stays byte-identical. Its only calls out are the `victory_gpu::*` notices of the facade
(`vendor/victory-gpu-facade/src/memory_notices.rs`). The HLE still performs the system calls itself (sections,
`MapViewOfFile3`, placeholders, `VirtualFree`), so the pool **overlays** what Wine made. This is the arrangement the Wine
pool test proved (pieces over Wine-reserved ranges; `UNMAP_FORGET`, architecture 5.4, `15-m4-plan.md` Memory) and it
needs exactly these hooks, in the order the HLE calls them [code]:

| HLE function (xmem.rs) | Hook it calls | What the bridge does |
|---|---|---|
| `XMemVirtualAlloc` :75 | `title_memory_allocated(at,len)` :172 (not for 64 KiB placeholders), `title_memory_placeholder(at,len)` :175 | `Extents::reserve(at, len, Reserved or Placeholder)`. Also `title_memory_replacing_placeholder` :129 (commit over a placeholder) -> `Extents::commit` |
| `XMemAllocatePhysicalPages` :635 / `Free` :713 | `title_memory_section(section, bytes, committed)` / `title_memory_section_gone(section)` (facade memory_notices.rs; HLE call sites not re-checked here) | allocate / free the pool run for the section, keyed by section handle: page `i` of the section is pool page `run.first + i` (pool identity = (section, index)) |
| `map`/`show` :1713, :1745 (via `XMemMapPhysicalPages` :1189, `Scatter` :1250, `map_alias(es)` :1293, :1317, `change` :1535) | after success: `title_memory_remapped` :1723/:1577, `title_memory_view(at,len,section,offset)` :1725/:1578, `title_view_shown` :1782 | `Extents::show`; translate (section, offset) to pool pages; **one batch call** `pool_map_batch` over `at` (overlay with `MAP_FIXED`); the copy of the section's current bytes into a pool page the first time that (section, index) is overlaid |
| `unmap` :1848, `change` :1548 | before the system call: `title_memory_unmapping(at,len)` :1877/:1548, `title_memory_splitting` :1875; after: `title_memory_placeholder` :1582 | `Extents::unshow` -> `pool_unmap` with `UNMAP_FORGET` (touches no address space, so it is safe before Wine replaces the view) |
| `title_virtual_free` :1992 (the title's `VirtualFree`) | `title_memory_freed(at,size)` before the call (not for `MEM_PRESERVE_PLACEHOLDER`) | `Extents::release(at, 0)` or the partial form -> forget the returned stretches |
| DirectStorage `into_destination` (dstorage.rs:1594-1617) | `kernel_writing`, `kernel_will_write`, `title_memory_written` | no pool action for raw destinations (the bytes land in the overlaid pages, which are the pool's). **Page-list destinations go through the section's pages:** [unmeasured] whether they write the Wine section memory or the overlaid view; check in step A, because a write to the Wine section after its pages are overlaid would be lost |

Facade hooks to add (all in `vendor/victory-gpu-facade`, which this step may not touch; the other agent owns it): a
`pool_bridge` module that holds a `trait PoolBackend` (the unix call in the live build, a fake in tests), the
`Extents` instance, the (section, index) -> pool page table, and is called from the existing notice functions
above. The notices carry no return value, so a failed overlay is recorded and counted (and the title keeps
working on Wine's own view of that range: that is the "keep individual unsupported ranges on the existing path" of
the plan).

### 3.3 Address to offset

The pool maps at the title's own addresses (the unix library lives in the Wine process; `pool_map` over the title
address), so there is no host offset: the mirror covers `[mirror_base, mirror_base + span)` with
`mirror_base = 0x1_0000_0000` rounded down (the HLE's lowest address, xmem.rs:73) and
`offset = address - mirror_base` (`Mirror::contains`, `Pool::gpu_view`); the shader address is
`mirror_bda + offset` (world.rs `mirror_bda`). The replay's `AddrSpace::host` offset form (world.rs:8-19) stays
for replay only.

### 3.4 Serialisation of remaps against GPU use

State today: one mutex over the page table and bind queue (lib.rs `Pool::state`) and a `paced` mutex for flushes;
a flush signals a binary semaphore the next submission waits on (mirror.rs:222-279); the rebind is not ordered after
submissions in flight (row 9). **[design]** rule, in the order it must be built:

1. **Epoch.** Each `map_pages`/`unmap` that changes a slot increments `Pool::epoch` under the state lock; the
   renderer's `ensure_bound` for a submission records the epoch it saw.
2. **Retirement serial.** The renderer keeps a monotonically increasing submission serial and a timeline
   semaphore that signals it (one per queue). A slot whose bound page changes (`ensure` finds a different key,
   mirror.rs:167-177) records `needs_after = last serial that named the slot`; the bind is sent with a wait on the
   timeline semaphore at that value. (`BindSparseInfo` accepts timeline waits.) This replaces the shortcut at
   mirror.rs:267-270.
3. **Deferred page reuse.** `free_pages` of a page that a not-yet-retired submission named goes to a deferred list
   released at retirement; the title's own page numbers stay opaque and are never reused sooner.
4. **CPU side.** The CPU never waits: a remap by an HLE thread takes the state lock briefly (queue only); the
   renderer thread flushes. A title thread that reads a range the GPU is writing is not serialised by this (staged:
   section 3.5).

### 3.5 What stays staged

- Textures (the console tiled layout needs a conversion; unchanged, architecture 5.4) and images the GPU writes.
- Memory from the HLE's default allocator (`XMemAlloc`, xmem.rs:320-352) and 4 KiB allocation classes: stay on the
  existing path until measured; counters say how many bytes.
- Descriptor heaps and shim-owned memory (architecture 5.5): later.
- Any title range whose overlay failed, or any `VirtualAlloc` outside the console calls (row 11).
- GPU-written ranges read by CPU physics (ocean textures, `02-ruled-out.md` B1): the pool shares bytes, but ordering
  against GPU completion is the existing wait/fence work (step 9 of the M4 plan), not this one.

## 4. The next two steps

### Step A: xmem on the pool with the null renderer (about 4 sessions)

Work: (1) `tessera-native`: one `Gpu`+`Pool` owner (3.1); new ABI entries `pool_map_batch` (array of {class, pages,
address} with all-or-nothing prevalidation: slot range, pages allocated, mirror range; map only after the whole
batch validates) and `pool_forget_ranges`; (2) facade `pool_bridge` (3.2) with a `PoolBackend` trait; (3) counters: failed
overlays, bytes of ranges still on Wine's views, remap time per frame, shmem and VRAM use; (4) check
whether DirectStorage page destinations write the section memory.

Tests: CPU: `Extents` against a recorded sequence of xmem notices (a fake backend that records calls) including
alias-in-batch and failed-batch rollback; Wine: the existing xmem tests of the vendored HLE with the pool backend
on, each printing `RESULT: PASS`; boot of the copied checkpoint with the null renderer on the pool (user run, `go`).

**This is wrong if:** (a) any title read of an overlaid range returns bytes different from what the title wrote
(a checksum of the first and last 64 bytes of every overlaid page against Wine's view before the overlay,
logged by the bridge) - the overlay then cannot replace Wine's views; (b) remap time per frame in the null-renderer boot
exceeds the 26.4 ms `CopyPageMappingsBatchX` figure of the baseline (`STATE.md`, run C) - the pool route is then
not cheaper than what it replaces; (c) the boot logs any map failure or the title's physical-page loads write
to the Wine section after overlay (row for DirectStorage above).

### Step B: attach the renderer to that pool (about 3 sessions)

Work: `World::with_pool` (3.1); drop the copy stage for ranges inside the mirror whose overlay succeeded; the
epoch / timeline-semaphore rule and deferred reuse (3.4); counters for fallback bytes, cold pages, bind time and
wait time; keep the old copy path behind a switch for same-run comparison.

Tests: card tests, one at a time, kernel log checked: replay of frame 1 on the shared pool still draws 9,381 of
9,386; a synthetic scene that remaps a slot between two submissions and checks both pictures; the in-flight rebind
test of this step turned into an asserted ordering test once the timeline rule exists; a live short run (`go`)
with the old copy stage off for covered ranges.

**This is wrong if:** (a) the copy stage still moves more than a small fraction of the 167-260 ms
worth of bytes the first live run copied (counter: "copied" in `tessera-live: present N` lines) - the sharing then
does not reach the ranges the draws read; (b) bind plus wait time per frame is above about 2 ms
in steady state (the lazy-bind measurement in architecture 5.3 says about 5 ms for an ordinary frame, so the plan
is at risk if it does not fall under it with merging); (c) a replayed or live picture differs from the copy path's at equal
draw counts (a stale-bind hazard, the in-flight rebind test's K above 0).

## 5. What is not verified

- Nothing in this note or in the code was run on the card. The Vulkan tests are written, not run.
- Whether RADV offers the sparse dma-buf configuration (`vkGetPhysicalDeviceExternalBufferProperties` answer) is
  unmeasured; whether `SHADER_DEVICE_ADDRESS` is accepted on a sparse residency buffer is unmeasured. The first
  ignored test prints both.
- Whether a validation layer accepts the sequence: none is installed (architecture 5.3 says so), so "valid by
  the letter" rests on the VUIDs cited, not on a layer run.
- The HLE call sites of `title_memory_section*` and the DirectStorage page-destination path were not re-read in
  full.

## 6. Sources

- Vulkan: `VUID-VkSparseMemoryBind-memory-02730` and the sparse chapter:
  <https://docs.vulkan.org/spec/latest/chapters/sparsemem.html#VUID-VkSparseMemoryBind-memory-02730>;
  `vkGetPhysicalDeviceExternalBufferProperties`:
  <https://docs.vulkan.org/refpages/latest/refpages/source/vkGetPhysicalDeviceExternalBufferProperties.html>;
  buffer device address: <https://docs.vulkan.org/spec/latest/chapters/resources.html#VUID-VkBufferDeviceAddressInfo-buffer-02601>;
  `vkQueueBindSparse`: <https://docs.vulkan.org/refpages/latest/refpages/source/vkQueueBindSparse.html>.
  These were cited by the plan; the VUID wording above (03339 for device-address memory) is from memory of the
  specification and was not re-fetched in this step.

## 7. Process note

After the code and tests were written and `cargo test -p tessera-pool --lib` passed (9 tests), the shell began to
fail with a disk quota error on the volume holding Claude's temporary directory, before the test targets, clippy,
`tools/build-native.sh` and `tools/policy-check.sh` could be run. Those four are therefore unrun; see the report.
