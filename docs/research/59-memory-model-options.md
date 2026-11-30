# 59. The memory model: the options of R4, with evidence (2026-11-30)

Input to decision R4 (`docs/SYSTEMATIC-PLAN.md`, R4; proposed entry D16 in `docs/decisions.md`). Read-only work:
nothing was built, run or measured for this note, no GPU was used. The user decides (Gate 2).

Labels: **measured** (run or command named; one run is one sample), **sourced** (a file and line, or an earlier note),
**checked** (a VKtory or VIctory-xmem line opened for this note), **guess**. VKtory is read at `1867bc2`, VIctory-xmem
at `cd811c1` (newer than the commits research/49 and 51 cite, so their line numbers are not reused here). Numbers from
VKtory or VIctory-xmem are their authors', on an RX 9070 XT; none is measured here and none is a planning number
(research/55, 56). The four VKtory scout reports are outside the tree in `<work>/vktory-scouts/`; research/58
summarises them.

## 0. What is being decided

How title memory reaches the GPU, and how title writes, GPU writes and mapping changes become visible to the other
side. The five options R4 names, plus two hybrids:

| | Option | One line |
|---|---|---|
| A | Copy and compare (today) | the renderer reads, hashes and copies every named 64 KiB slot per submission |
| B | Copy, with writes known at the source | as A, but only slots someone reports as written are read |
| C | Shared pages through a patched driver | VIctory-xmem's Mesa patch aliases driver memory at title addresses |
| D | Shared pages through standard Vulkan external memory | VKtory's umem: dma-buf `mmap` at title addresses, sparse window, stock driver |
| E | tessera's pool | research/31-34 overlay over Wine's views, plus the renderer step of research/48 |
| H1 | E with umem's ordering | E, with D's bind ordering and completion rules, the HLE untouched |
| H2 | H1 with umem's HLE model | H1, plus the HLE edit that makes physical pages pool pages from the start |

D and E share one mechanism (an exported driver allocation, `mmap` with `MAP_FIXED` at the title's address, a sparse
buffer for the GPU). They differ in where they hook in (inside the HLE against beside it), in the GPU address form, in
bind ordering and in GPU-only spaces. This note keeps them apart because the HLE rule separates them.

### 0.1 The baseline costs (measured, one run each, ms a present on the `tessera-live` thread)

| Run | Build, output | Draws a present | Wall | Copy stage | of it `desc_heap` | `root_srv` | `desc_buffer` | Descriptors | Record | Fence | GPU |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| live 8, heavy period (research/38) | `30eb38a`, default size | 13,251 | 637 | 330 | 169 | 98 | 58 | 56 | 57 | 34 | not printed |
| live36, presents 1261-1441 (research/57) | 2026-11-30, 1080p output (D15) | about 8,000 | 196-198 | 90-91 | 3.6-4.1 (with samplers) | 33-35 | 46.5 | 37-38 | 26 | 23-24 | 32 |

- The two rows are different builds, output sizes and scenes. `desc_heap` is 169 ms in one and about 4 ms in the other.
  Between them the launcher defaults changed (`TESSERA_DESC_READ=reach` and `TESSERA_STAGE_PER=present` for
  `desc_buffer,root_srv`, STATE "RESUME HERE 2026-11-29 20:45") as well as the output size; which change caused the fall
  is not isolated. This note judges every option against **live36**. No option is credited with run 8's 169 ms.
- The timers overlap and do not sum to the wall (research/57). The title waits on the renderer the whole frame
  (research/53 section 6, live27).
- The only pool-on figure is livepool1 (STATE, 2026-11-29 20:22): copy stage 62.6 ms at 7,957 draws, with a black
  world and 96 % of slots counted "changed" by the epoch false change. It is not comparable with either row.

### 0.2 What no memory option touches

Sourced from the rows above and research/53, 57:

- **Record** (26 ms) and **fence** (23-24 ms) are the renderer's own serial work. Releasing the title at the fence,
  which every shared option needs (0.3), can make the fence line longer (guess).
- **Descriptor decode and write** (37-38 ms, about 81,000 host writes a present, research/57). Sharing removes only
  the `ensure_range` staging inside it (research/44). The `vkGetDescriptorEXT` call and the per-slot state stay.
- **GPU time.** Replay of frame 1: class S 64-70 ms, class V 52.8 ms (measured, research/53 section 2). Live at the
  1080p output: 32 ms (live36). Shared title memory in system memory (class S, or VKtory's GTT kind) is read by the
  GPU over the bus. What that costs live is not measured on this card. VKtory's own docs list "GPU reads of title
  buffers over PCIe" as unmeasured (shaders-gpu scout, section 3 item 8).

### 0.3 Three orderings every shared option needs

With shared pages the GPU reads title memory when the work executes, not when the title calls Execute. Three orderings
then become correctness rules:

| | Rule | VKtory (checked) | tessera now |
|---|---|---|---|
| O1 | The title learns a submission is done only after the GPU passed it, and may not reuse inputs before | a fence thread asks the unix side for the (fence, value) pairs the GPU has reached and only then reaches the title's fences (`crates/victory-gpu/src/vklive.rs:59-100`) | the title is released at submit (research/53 section 1, `live.rs` synchronous hand-off); W5a, "release at the fence in shared mode", is planned and not built (`docs/plan-2026-11-30.md:118`). Ranked first among the causes of the pool's black world (research/53 section 7) |
| O2 | A page-mapping change applies after the work submitted before it and before the work after it | `greenfield/vkback/src/maporder.rs:1-27`: the call is released to a remapper only after every earlier submission reached the GPU; a counter flags any address resolved in a page remapped ahead of the renderer | the shim applies the mapping at call time on the calling thread, right after recording the event (research/30 section 1.1; re-read at HEAD: `crates/tessera-shim/src/queue.rs:613-623`). Not built |
| O3 | A sparse rebind or unbind lands after GPU work that may still read the old binding; freed memory is kept until then | `greenfield/umem/src/binds.rs:1-39` (design), `:319-336` (`bind_wait`: every submission waits for the bind timeline), `:420-458` (`prepare`: each flush waits for the previous flush and the renderer's timeline at its last submitted value), `:518-547` (`bury`, `reap`: chunks freed after both timelines pass) | research/31 defect 9, open. Re-read at HEAD: the mirror orders flushes with binary semaphores and no timeline; the `// shortcut:` at `crates/tessera-pool/src/mirror.rs:410-414` says a rebind with a submission between is ordered only by the queue; the ignored test `rebinding_a_slot_retired_and_in_flight` (`crates/tessera-pool/tests/shared_memory.rs:313`) reports what one run shows |

Option A needs none of the three: the copy is taken at submission. Option B needs none either.

### 0.4 The HLE rule

tessera vendors the HLE byte-identical (sourced: research/31 section 3.2, research/34 section 1.4; research/33: "`vendor/
victory-hle` was not edited"; the bridge lives in `vendor/victory-gpu-facade`). research/15 line 13 records an
alternative in which the HLE stays byte-identical "except `xmem.rs` and `d3d12x.rs:14-26`", and says "Not yet decided
by the user." So whether an `xmem.rs` edit is allowed is itself an open question for the user. Options D (in full) and
H2 need that edit. A, B (except store patching, which edits the loader), C (as tessera would use it), E and H1 do not.

## 1. Option A: copy and compare (today)

**Needs.** Nothing new from Mesa, Wine or the kernel: as today (stock RADV, Wine 11.20 with the view-index wineserver
of research/29-30). HLE unchanged.

**Removes.** Nothing. **Leaves.** All of 0.1: in live36 the copy stage is 90-91 ms, of it `desc_buffer` 46.5,
`root_srv` 33-35, `desc_heap` and samplers 3.6-4.1; 12,490-12,570 pages read a present, 340-347 changed (measured,
research/57). Most of the stage is reading slots that did not change.

**Breaks or unknown.**
- Copy-stage tuning is frozen by agreement (research/55, item 1).
- GPU results do not reach title memory unless landed by `TESSERA_LIVE_READBACK` (live25), and only for copies, not
  UAV writes (research/53 section 8).
- Stage-per-present is unsafe for `desc_heap` (167 changed re-reads a present, run 8, research/38) and the skip
  predictor missed (run 3, STATE table).

**Answers of research/31-34.** None; they are about sharing.

**Smallest experiment.** None needed: A is the control. Every shared-option run needs an A run in the same window at
matched draws (`POOL_XMEM` unset), per CLAUDE.md's one-run rule.

## 2. Option B: copy, with writes known at the source

Four ways to know what was written:

| | Mechanism | Evidence |
|---|---|---|
| B1 | Windows write-watch (`GetWriteWatch`) | **measured, live16** (STATE): refused (`last_error=87`) for every `root_view` range (363), every `descriptor_heap` range (16) and every video plane (9): views of physical pages, or small private heaps. Allowed for some textures (569 of 2,357) and vertex buffers (59 of 1,350), at 44 us a call |
| B2 | Guards (protection change and fault) | old design, `02-ruled-out` C1 and C2: about 80 us a block for a full guard cycle; most tuning switches null, two helped (STORE_BESIDE, HELD_BY_XMEM: frame down 5-10 % and 89.6 to 84.0 ms) |
| B3 | Kernel tracking (userfaultfd write-protect, `PAGEMAP_SCAN`) | `02-ruled-out` C1: polling per submission ruled out; once a frame over a small set not ruled out |
| B4 | Patching the title's descriptor stores | coasting and VKtory (`crates/victory-gpu/src/port_descriptors.rs`, off by default in VKtory, no result in its docs; vkback-cpu scout 2.2). Six store sites of one title build. tessera's own history: `PORT_DESCRIPTORS` ran in the old tree (run 43: works under Wine, no gain seen, weak comparison, `02-ruled-out` C2); the hook is stubbed off in tessera's facade (`on()` is false, research/16 line 83); coasting's patch windows match this title build on disk (measured, STATE) |

**Needs.** B1: stock Wine, but it is refused where it matters. B2, B3: stock. B4: a patch of the title's code bytes through
the vendored loader (one title build), not an HLE edit. The vendored loader already patches title code for the output
mode (`vendor/victory-loader/src/resolution.rs`, identical to the old tree's file, measured with `diff -q`; research/55).

**Removes, at best.** The read and hash of unchanged slots. In live36 that is most of 90-91 ms (12,490 read, about 345
changed), but only for sites the mechanism covers. B1 cannot cover the three large sites (measured). B4 covers
descriptor-heap stores only; the heap now costs 3.6-4.1 ms (research/57 idea 2: "small budget"). For `root_srv` and
`desc_buffer`, the bytes behind views are written by the title's general code, by DirectStorage and by the GPU; no store
site list covers them (guess).

**Leaves.** Copying changed bytes, descriptors, record, fence. GPU results still do not reach title memory.

**Breaks or unknown.** Every writer must be seen: aliases, `ReadFile`, DirectStorage, GPU writes (research/57 idea 2).
B4 is tied to one executable build.

**Answers of research/31-34.** None.

**Smallest experiment (no GPU).** A dry replay of a recorded frame (`tessera-replay` with `TESSERA_DRY=1`, as
research/41) with a new counter (it does not exist yet) that counts, per present, the bytes of named ranges that changed since the previous submission against
the bytes the stage would read. That is B's ceiling. Wrong for B if the changed share is not small. Caveat (guess): the
trace's memory changes come from what VIctory's recorder saw (architecture section 7), so they may under-count writes.
B1 needs no new run for the big sites: live16 already refused them.

## 3. Option C: shared pages through a patched driver (VIctory-xmem)

**Mechanism (checked, `patches/mesa.patch` at `cd811c1`).** A vendor structure `VkMemoryAliasInfoRADV` (`:185-196`)
asks RADV to map a buffer object at a given CPU address. Mesa itself calls `mmap(..., MAP_SHARED | MAP_FIXED, ...)` on
the object's dma-buf (`:1009`). The GPU address range is filled with `AMDGPU_VA_OP_REPLACE` mappings of the pool
objects into a mirror object (`:486-493`); unmapped ranges map a zero object (`:439-467`). This is not sparse binding.
research/49 A (older commit): shaders derive chunk and offset from the raw title address; a 64 KiB coverage bitmap
gates every GPU use, with the copy path as fallback.

**Needs.**
- Mesa: a patched RADV (1,514-line patch, pinned to Mesa 26.3.1, research/39). This machine runs 26.2.5. The build of
  research/39 lives in the fork's own `deps/` and predates `cd811c1`, so a probe today means rebuilding part of a fork.
- Wine: xmem's wineserver patch is a view tree; tessera already has its own view index (research/29-30). The vkd3d
  patch does not apply: tessera has no vkd3d (D4).
- Kernel: stock amdgpu.
- HLE: as tessera would use it, the alias call would come from `tessera-native` on the same notices the bridge uses, so
  no HLE edit (guess). Wine's section views would still exist under the alias, so the seeding, DirectStorage and
  double-memory issues of E remain (guess).

**Removes.** The same copy-stage work as D and E. Whether its bind path (`VA_OP_REPLACE`) is cheaper than
tessera's sparse binds (45-50 us a page with residency, measured, architecture 5.3) is not measured. Both are amdgpu
VA ioctls (umem's comment puts RADV's sparse ops at 30-56 us in those ioctls, `binds.rs:200-222`, checked; their card).

**Measured here (research/39).** The patch works on the RX 6800 through the first screens with no GPU fault; both runs
crashed in vkd3d-proton before gameplay; no gameplay rate.

**Breaks or unknown.** A driver fork to keep in step with Mesa. The user's standing rule: forks are read, not run
(STATE, 2026-11-29 13:20). Using the fork's driver patch under tessera is not running the fork, but it is close to it,
and needs the user's explicit word.

**Answers of research/31-34.** Nothing tessera's own pool runs did not answer. The coverage bitmap with a copy
fallback (research/49 A) is a design input for E.

**Smallest experiment (GPU).** A C probe in `experiments/`, against a patched RADV selected for that process only
(rebuilt from the fork's patch, which conflicts with the standing rule that forks are read, not built or run, unless the
user lifts it): alias one dma-buf page at a chosen address, read it by compute, time alias and unalias against the
sparse bind figure above. Needs the user's word for the GPU and for using the fork's patch. Not recommended unless
binds prove to be the limit in E or H1.

## 4. Option D: shared pages through standard Vulkan external memory (VKtory umem as the worked example)

### 4.1 Mechanism (checked)

- **CPU side.** Each piece of title GPU memory is `vkAllocateMemory` with dma-buf export and the device-address flag,
  a plain buffer bound at 0, and the fd from `vkGetMemoryFdKHR` (`greenfield/umem/src/lib.rs:734-767`). The fd is
  `mmap`ed `MAP_SHARED | MAP_FIXED` at the title's address (`:438-444`); an unmap replaces the range with an
  inaccessible anonymous reservation (`:447-451`). All three memory kinds require `HOST_COHERENT` (`:611-615`).
- **GPU side.** A 128 GiB sparse buffer with `SPARSE_BINDING | SPARSE_RESIDENCY | DEVICE_ADDRESS_CAPTURE_REPLAY` and a
  requested opaque capture address; the bias is what came back and must agree across windows (`:925-946`; constants
  `:95-105`). The device refuses to start without sparse binding and capture replay (`:597-599`). The window buffer has
  no external-memory declaration (same `:925-946`; tessera fixed this on its side, research/31 defect 1).
- **Binds.** Ordered on two timelines (0.3, O3). A sender thread makes the `vkQueueBindSparse` calls outside the
  submission thread and the title's threads (`binds.rs:252-298`); adjacent binds merge (`:85-100`); a pending bind of
  the exact same range is replaced, and a range changed twice forces a flush (`:365-395`). Lazy unbind exists and is
  off by default (`:200-222`).
- **HLE (`crates/victory-hle/src/modules/xmem.rs`).** With the pool on, a physical-page section's own pages are never
  used (`:610-612`); HLE writers (DirectStorage) write through the pool's window, a second `mmap` of the same pages
  (`:631-634`, `crates/victory-hle/src/modules/umem.rs:604-633`). A CPU view is a placeholder split, a private
  no-access commit, the umem `mmap` over it, then a protection change to read-write (`xmem.rs:2241-2292`). A view in a
  reservation the console marks GPU-only gets only a sparse bind, no Wine call and no `mmap` (`:2241-2252`,
  `:2331-2334`; `greenfield/umem/src/mapping.rs:203-226` skips the `mmap` when `cpu` is false). Committed title
  reservations are committed whole and get one buffer object (`xmem.rs:150-161`, `:205-209`). The title's decommit
  inside such a reservation is turned into zeroing by the CPU and never reaches Wine (`:2580-2590`).
- **Pool chunks of 64 MiB** (`crates/victory-hle/src/modules/umem.rs:426-432`, a comment with their measurement: RADV
  puts every buffer object on every submission's list; 4 MiB chunks cost 2.4 ms a submission, 64 MiB 0.37 ms).
- **Reads by the CPU.** VRAM and write-combined kinds are never read by the CPU (`lib.rs:1152-1158`). A comment says
  `process_vm_readv` refuses umem's mappings and reads small values through a pipe `write()` instead
  (`greenfield/vkback/src/selfread.rs:146-157`). That is a comment, not a measurement.

### 4.2 What it needs

- **Mesa.** Stock RADV. Measured by the caller today (research/58, `vulkaninfo`, Mesa 26.2.5): `sparseBinding`,
  `sparseResidencyBuffer`, `bufferDeviceAddressCaptureReplay` (core struct) true, every extension umem enables listed.
  **Not tested:** whether RADV places a sparse buffer at a requested capture address on this card. Sparse alignment is
  64 KiB here (measured, `experiments/sparse-mirror`); umem accepts 4 KiB-granular binds, which is below that.
- **Wine.** VKtory documents stock Proton Experimental 11 (sourced, scout). tessera runs Wine 11.20 with its own
  view-index wineserver. Measured here: protection changes on pool pieces pass through Wine unharmed (architecture 5.4).
  Not measured here: `VirtualAlloc2` with `MEM_REPLACE_PLACEHOLDER` followed by an `mmap` over the commit, on 11.20.
- **Kernel.** Stock amdgpu dma-buf `mmap` and timeline syncobjs. `vm.max_map_count` is 1,048,576 (measured,
  research/34 section 5); their doc counts about 240,000 mappings (sourced).
- **HLE.** **Breaks the byte-identical rule:** all of the `xmem.rs` edits above.

### 4.3 The address form, and why tessera does not need capture replay

tessera's mirror is one sparse buffer over a fixed title range, so a shader address is `mirror_bda + (title -
mirror_base)` (research/31 section 3.3, research/48), which is the title address plus one constant, as in umem. Capture
replay adds two things: the same bias for several windows (umem's windows past the first), and an address chosen
before the device exists. tessera's single mirror needs neither (the measured mirror creates up to 16 TiB,
architecture 5.3; livepool1 ran a mirror of about 1 TiB). So the untested capture-address question gates only umem's
window form, not H1 or H2 (guess, from reading both address forms; no run). umem's 64 flat 2 GiB views (`greenfield/vkback/src/flatviews.rs:1-34`) replace a page
directory that tessera still has (t254); that is a translator question, separate from R4.

### 4.4 Which tessera costs it removes and leaves

- **Removes (guess for tessera; code for VKtory):** the copy-stage work of `root_srv` (33-35 ms) and `desc_buffer`
  (46.5 ms) in live36, because buffer views and root views become device addresses (`greenfield/vkback/src/lib.rs:2601-
  2620` for root views, checked), and the `ensure_range` staging inside descriptor writes (research/44).
- **Leaves:** the heap sync (VKtory still finds changed slots by write-watch and guards; their doc puts it near 11 ms a
  frame, sourced); descriptor bytes; record; fence; texture conversion (a GPU detile pass in VKtory); GPU time of class S
  reads (0.2).

### 4.5 What breaks or is unknown

From the umem scout, each re-checked where a line is cited:
- Partial frees inside a chunk are handed out again at once (`lib.rs:893-904`, checked): the next commit can reuse the
  range while earlier GPU work reads it.
- Binds are eager: every view and unview is a sparse op (their doc: 26-31 s of `vkQueueBindSparse` per 45 s of stream-in,
  sourced). tessera's lazy binds are cheaper on that axis (measured, architecture 5.3: 18 ms against 238 ms for a burst).
- Unbound pages read zero and drop stores (`residencyNonResidentStrict`, measured 1 on this card,
  `experiments/sparse-mirror`); their author calls this "not proven against the console" (sourced).
- Allocations under 64 KiB and the default host heap are not umem memory (sourced, scout W7).

### 4.6 Answers it gives to research/31-34

Section 7 has the table. In short: defect 9 (O3), DirectStorage page lists and double counting (by the HLE edit),
`process_vm_readv` (a comment agreeing with pool1).

### 4.7 Smallest experiments

- **D1 (GPU, no game).** The capture-address probe of research/58: a 128 GiB residency sparse buffer at the requested
  address; record the returned address, the bias of a second window, and whether a 4 KiB-offset bind is accepted. Needed
  only if umem's window form is adopted (4.3).
- **D2 (GPU memory, no draw, no game).** research/34 section 7 item 5: one class S dma-buf `mmap`; does
  `process_vm_readv` read it, does `/proc/self/mem`, does a pipe `write()`. tessera's renderer reads title memory with
  `process_vm_readv` (`world.rs`, research/48), so this matters for every shared option's fallback reads.
- **D3 (GPU, game).** Only after the user allows the HLE edit: a null-renderer boot like pool3 with the section-less pool,
  compared with pool3 and pool4 on `bridge_ms`, shmem and MemAvailable.

## 5. Option E: tessera's pool (research/31-34) and its renderer step (research/48)

**Mechanism.** Built. The HLE makes its Wine sections and views as before; the facade bridge overlays each view with
pool pages keyed by (section, index), seeds them from Wine's view, repairs DirectStorage page-list writes by copying them
from the section onto the pool (remedy A of research/34 section 1.4), and forgets views before Wine unmaps them
(research/33). The GPU sees the pool through one sparse mirror with lazy binds (D13). The renderer routes pooled slots
without staging (research/48 steps 1, 3, 4).

**What it covers.** Only views of physical pages. Private commits made through the console calls are recorded as
extents and not overlaid (read: `vendor/victory-gpu-facade/src/pool_bridge.rs:706-715`, `allocated` only records;
research/34 section 3.2). The bytes counters of the pool runs count view bytes. research/41 puts on private pages nearly
all vertex-buffer bytes (49.8 of 50.2 MB), all index-buffer bytes (12.4 MB), 19.6 of 508 MB of root-SRV bytes and about 5 %
of descriptor-buffer bytes in frame 1. Those stay on the copy path in E and H1. VKtory covers them by putting one buffer
object under each committed reservation (`xmem.rs:205-209`, checked), an HLE edit.

**Needs.** Stock Mesa; Wine as today; stock kernel with a high `vm.max_map_count`; the HLE byte-identical (only the facade
is edited).

**Measured (STATE, one run each).**
- pool1: RADV's sparse dma-buf export works in the title's process; Wine's `Read/WriteProcessMemory` failed on every
  pool page (10,710 of 10,710).
- pool2: a direct copy instead passes every check; one section could not get a run inside a 4 GiB chunk.
- pool3: runs across chunks: 15.45 GB of title memory on pool pages, 194 MB on Wine, `sections_failed=0`.
- pool4: the DirectStorage repair copied 4.63 GB with 0 failures; `unshown_section_writes=0`; `bridge_ms` 28,607
  cumulative, none on the presenting thread; MemAvailable 5.35 GB in the world (pool1: from 21 to 7.5 GB; shmem 6.3 GB at
  the end of pool3).
- livepool1: the world is black; nothing crashes. livepool2: binds are not the cause (`unbound_at_use` 29 at present
  1,081).
- research/41 (dry replay, frame 1): 94.79 % of named buffer bytes are on physical pages; the view heap is entirely
  physical. This bounds what the overlay can cover in that frame.

**Removes (expected, not measured with a right picture).** The copy-stage work of pooled slots at all three sites, and
the `ensure_range` staging of descriptor writes. How much of live36's 90-91 ms that is: unmeasured, because livepool1's
62.6 ms is inflated by the epoch false change (every pool epoch change marks every Wine-backed slot changed: STATE
livepool1, `world.rs` 745, `staged.rs` 92 and 210-213).

**Leaves.** The copy stage for private commits (above); descriptor decode and write, record, fence; Wine's remap calls (the overlay saves nothing on the remap path
and adds 0.3 to 5 ms of system calls a frame, research/34 section 6; tessera's `CopyPageMappingsBatchX` was 22.9 ms a
frame on another thread in live27, 18.6 of it waiting for a lock, research/53 section 6); the bridge's own CPU
(28.6 s cumulative in pool4, off the presenting thread); the second copy of section pages in memory.

**Breaks or unknown.**
- The black world. Candidates ranked in research/53 section 7: release at submit (O1) first.
- The epoch false change (above).
- O2 and O3 are not built (0.3).
- Mixed Wine and pool aliases of one page need one ownership rule (research/48).
- The pool requests no `HOST_COHERENT` bit (class S asks host-visible and cached, `crates/tessera-pool/src/lib.rs:
  406-414`; the type is the first match, `gpu.rs:214-219`). On this card every host-visible memory type carries
  `HOST_COHERENT` (sourced from the measured type list in `experiments/sparse-mirror/README.md`: the host-visible types are 2
  (0x6), 3 and 4 (0x7), 5 and 6 (0xe), 8 (0xc6), 9 (0xc7) and 10 (0xce); bit 0x4 is `HOST_COHERENT`), and, derived without a run, class S lands on
  type 5 (0xe), the first match inside the sparse buffer's `memoryTypeBits` 0x7ad. So research/48's "verify class S coherency"
  holds at the property level on this card and driver version. The pool does not require it, so a driver that offered a
  non-coherent cached type first would change that.

**Smallest experiment (GPU and game, the user's word).** The agreed next step (STATE, "Next (agreed order)"): W5a
(release at the fence in shared mode) and the epoch false-change fix, then one livepool run at matched draws. Gate as
agreed: picture not black, copy stage under 30 ms. Wrong for E if the world is still black with W5a in, or the copy
stage stays above 30 ms with every slot pooled.

## 6. Hybrids

### H1: E with umem's ordering, HLE untouched

What it takes from D, all on tessera's side of the facade:
- O3 as `binds.rs` does it: each flush waits for the previous flush and for the renderer's timeline at its last submitted
  value; each submission waits for the bind timeline; chunk frees wait for both. This closes research/31 defect 9. It
  works with tessera's lazy binds (a lazy bind is queued before the submission that names it; guess that nothing else
  changes).
- A bind sender thread, so `vkQueueBindSparse` is off the live thread (their measurement, ABBA: Execute end to submitted p99 58-84 ms with it
  against 104-108 ms without, sourced from the comment at `binds.rs:256-266`, checked).
- O1 as `vklive.rs` does it, which is W5a, then F2 (release at Execute) on top.
- O2 as `maporder.rs` does it: tessera's shim would hand the mapping to the native side in queue order instead of applying
  it at call time. Guess: this is the largest change of the three, since the HLE performs the Wine calls on the title's
  thread.
- Keep: tessera's offset mirror (no capture replay, 4.3), lazy binds, the external-memory declaration, 4 GiB chunks
  (fewer buffer objects than umem's 64 MiB; images and per-object allocations are not counted here, guess).

**GPU-only spaces under H1.** In VKtory the saving is that the HLE makes no Wine call for a GPU-only view
(`xmem.rs:2241-2252`). With the HLE byte-identical, the HLE still makes those calls (1 to 3 Wine calls a page under its
`PHYSICAL` lock, research/30 section 1.2), so that saving is not available. The facade could at most skip the overlay
`mmap` and seed for such views (2.75 us a page and one 64 KiB copy, research/34 section 6). It cannot tell which views
are GPU-only: the notices carry an address and a length only (`vendor/victory-hle/src/modules/xmem.rs:172, 175` pass
`(at, size)`), and the console flag that marks the space is not passed on (read). Guess: H1 gets nothing from GPU-only
spaces without an HLE change.

### H2: H1 plus umem's HLE model

H1, plus the `xmem.rs` edit of 4.1: physical pages are pool pages from the start, committed reservations get a buffer
object under them (so private commits are shared too), HLE writers use a pool window, CPU views are private commits with
the pool `mmap` over them, GPU-only views are binds only, decommits inside committed reservations
never reach Wine. What it would remove that H1 cannot: the copy stage for private commits, the seeding copies, the DirectStorage repair copies (4.63 GB in
pool4), the second copy of section pages in memory, Wine's calls for GPU-only views. Their sourced figure for the last:
host `mmap` calls 650k to 296k, mapping work 22.5 to 15.8 s in one boat run each (scout, umem section 3.2). Needs the
user's word on the HLE rule (0.4).

## 7. Open questions of research/31-34: who answered them

| Question | Answer | By |
|---|---|---|
| 31 s5: does RADV export the sparse dma-buf configuration in the title's process | yes | measured, pool1 |
| 31 defect 7: two pools, two devices | one pool on the renderer's device in live runs (`LIVE_USE_POOL`, research/48 step 1) | sourced (research/48); livepool1 ran that build |
| 31 defect 9: rebind ordered after in-flight use | open in tessera; umem's two-timeline rule is a complete design | sourced, `binds.rs` (checked) |
| 31 defect 11: title memory outside the console calls | open; umem also leaves the host heap out (a `// shortcut:`, scout) | sourced |
| 33 s7 / 34 s2.3: Wine process-memory calls and `process_vm_readv` on pool pages | Wine's `Read/WriteProcessMemory` fail on every page (pool1); a direct copy works (pool2). `process_vm_readv` untested here; umem's comment says it refuses | measured (pool1, pool2); sourced (`selfread.rs:146-157`) |
| 34 s1: DirectStorage page lists bypass the overlay | yes, 5.06 GB in pool3; remedy A repairs it, 0 failures (pool4); H2 removes the need | measured (pool3, pool4); sourced (`xmem.rs:631-634`) |
| 34 s1.4 case B: section writes while a page is unshown | `unshown_section_writes=0` in pool4 (one run) | measured, pool4 |
| 34 s3: share of named bytes under physical pages | 94.79 % of named buffer bytes in frame 1; view heap entirely physical | measured, research/41 (dry, one frame) |
| 34 s4: double counting of section and pool pages | present by design in E and H1 (shmem 6.3 GB at the end of pool3); absent in umem by the HLE edit | measured (pool3); sourced (`xmem.rs:610-612`) |
| 34 s5: `vm.max_map_count` | 1,048,576 here; pool1 logged no failed or destructive batch | measured (research/34 s5; pool1 counters, STATE) |
| 34 s6: overlay cost on the remap path | bridge 28.6 s cumulative, off the presenting thread (pool4); per-frame cost on the critical path not separated | measured, pool4 |
| 48: class S coherency | every host-visible type on this card is `HOST_COHERENT` (5, E) | sourced from a measured type list |

## 8. Comparison

Costs from live36 (one run). "Removes" means expected for that option and not measured with a right picture unless
stated.

| | A | B | C | D (umem in full) | E (pool) | H1 | H2 |
|---|---|---|---|---|---|---|---|
| Mesa | stock | stock | patched RADV, pinned | stock; capture address untested | stock | stock | stock |
| Wine | as today | as today | as today (own view index) | stock Proton 11 per VKtory; placeholder replace on 11.20 untested | as today | as today | as D |
| Kernel | stock | stock | stock | stock, high map count | stock, high map count | same | same |
| HLE byte-identical | yes | yes (B4 edits the loader) | yes (guess) | **no** | yes | yes | **no** |
| `root_srv` 33-35, `desc_buffer` 46.5 | stays | partly, where covered; B1 refused there | removed | removed | removed for slots on physical-page views; private commits stay | same as E | removed (H2 pools commits) |
| `desc_heap` 3.6-4.1 | stays | B4 could cut it | removed as a copy, sync stays | sync stays | removed as a copy, compare stays | same | same |
| Descriptors 37-38 | stays | stays | `ensure_range` part goes | same | same | same | same |
| Record 26, fence 23-24 | stay | stay | stay | stay (fence can grow with O1) | stay | stay | stay |
| O1, O2, O3 needed | no | no | yes | built in VKtory | not built | taken from D | taken from D |
| Run on this card | yes (live36) | B1 refused (live16) | first screens, then crash in vkd3d (research/39) | no | pool1-4, livepool1-2 (black world) | no | no |
| Smallest deciding experiment | none (control) | dry replay ceiling, no GPU | patched-driver probe, GPU | D1, D2 (GPU, no game) | W5a + epoch fix, livepool run (GPU, game) | in-flight rebind test asserted, GPU, no game; then E's run | D3 after the HLE decision |
| Decisions needing a dated note if chosen | none | D11 (B4) | D4, D5, D13 | D3, D5, D11, D13, D14 | D13 (when O3 lands), D14 (private commits not pooled) | D13, D14 | D3, D5, D11, D13, D14 |

## 9. Recommendation (a recommendation, not a decision; the user decides)

**H1.** Keep tessera's pool as the memory model, take umem's ordering (O3 as `binds.rs`, a bind sender thread, O1 as
W5a then F2, O2 as `maporder.rs`), keep the offset mirror and lazy binds, and keep A's copy path for Wine-backed ranges and
as the same-window control. Leave H2 as a separate question for the user (the `xmem.rs` exception of research/15),
to be asked only if a measured H1 run shows the seeding, repair or Wine remap cost on the critical path. Do not pursue C
(stock Vulkan does the same thing on this card's feature set, and the user's fork rule). Use B only where it is cheap and
covered (B4 for the heap at most); it cannot reach the large sites (live16).

Why (each item as labelled above): E is the only option that has run with the title's physical-page memory on shared pages on
this card (pool3: 15.45 GB of views on pool pages, 194 MB on Wine; livepool1), with the HLE byte-identical. Its private
commits stay on the copy path (section 5). Its open defects are the three orderings, which umem has built and
which do not need the HLE. The address form that only umem needs (capture replay) is not needed with one mirror.

Order, matching STATE's agreed next step: W5a and the epoch false-change fix first, one livepool run at matched draws;
then O3 behind a switch, checked first by the in-flight rebind test turned into an assertion (GPU, no game); then O2.

**This recommendation is wrong if:**
- the livepool run with W5a in still draws a black world, or its copy stage stays above 30 ms with the world on pool pages
  (then E's model has a fault this note does not name); or
- with H1 built, a measured run at matched draws shows the wall not falling by at least the copy stage it removed, minus
  any rise in fence time (then memory was not the limit, research/57's serial chain); or
- the bridge's or the remap path's time is shown on the presenting thread's critical path in that run (then H2's HLE edit
  is the cheaper route, and the HLE rule should be put to the user).

## 10. Not confirmed here

- Every VKtory and VIctory-xmem number is theirs, on an RX 9070 XT. None was measured here.
- VKtory lines cited from the scout reports and not opened for this note: `bufview.rs:77-140`, `memory_flat.rs`,
  `commit_range`'s kind mapping (`lib.rs:53-60`), the pool's VRAM spill rule, the 650k to 296k mapping figure.
- Whether RADV honours a requested capture address on this card (research/58).
- Whether `process_vm_readv` reads class S pool pages (D2).
- Whether Wine 11.20 accepts umem's placeholder-replace sequence over a dma-buf `mmap`.
- What the overlay and bridge cost on the critical path in a run with a right picture.
- The live share of named bytes on private commits (E and H1 leave them on the copy path); research/41 is one dry frame.
- Which launcher change took `desc_heap` from 169 to about 4 ms between run 8 and live36.
- `tools/policy-check.sh` was not run for this note.
