# Architecture

Status: design, 2026-11-28. Nothing below is built except the experiments named. Each section says what
is measured, what is sourced and what is a guess. Research behind it: `docs/research/`. Measured history
of the old design: `docs/knowledge/`.

## 1. What tessera is

A Linux-only way to run an Xbox Series title's x86-64 code with its graphics drawn by Vulkan.

The title runs unchanged as a Windows process under Wine, as it does in VIctory. What changes is
everything between the title's graphics calls and the GPU:

- VIctory keeps two copies of the title's graphics memory (system memory and video memory) and spends
  most of every frame keeping them in step.
- tessera gives the title memory that the GPU driver owns, mapped at the addresses the title expects.
  For buffer data there is one copy and nothing to keep in step. Three things are still derived from
  title memory and must follow it: converted textures, host descriptors, and images the GPU writes
  (section 5.4 and 6.4).

Windows is not a target. The memory model has no Windows equivalent.

## 2. Why: the measured problem

VIctory (7900XTX fork) on this machine, run 57 of 2026-11-27, frames of about 5,850 draws at the
checkpoint spot. Read from that run's log; the review that checked each line is
`docs/review-2026-11-28.md`. "All threads" means CPU time summed over threads, so it can exceed the
frame.

| Per frame | Measured |
|---|---|
| Frame time | 98 ms (medians 94 to 106) |
| The card busy | 47 to 53 % of the frame, which includes the old design's own hash, compare and copy passes |
| List calls from the title | 47,600 to 52,900 |
| CPU time translating those calls | 430 to 560 ms, all threads |
| Descriptor tables asked for / made | 18,800 / 11,300, 312 ms all threads |
| Heap slots looked at / new records mirrored | about 500,000 / about 23,000, 35 to 46 ms all threads |
| Title memory sent to the card | about 41 MB |
| Card results put back into title memory | 38 MB, 45 ms on the thread that does it |
| Texture refresh | 23 to 26 ms, all threads |
| Protection changes | about 965 (a sum of three counters) |

Other facts from `docs/knowledge/01-where-the-frame-goes.md`:

- The thread that submits work paces the frame; it was idle 2 ms of 98. Its time goes to memory sync.
- A run that skipped the sync of GPU-written memory was up to 2 to 3 times faster, in an older and
  slower state of the code, and drew a broken picture. The notes call that ceiling inflated, since the
  GPU may have skipped work on broken data.
- A Windows PC with a faster card and 16 CPU threads ran the same engine line at about 37 ms a frame
  with the card about 10 % busy (a report from that fork's author, not our measurement).

Two things follow.

1. **The CPU side is where the old design loses.** Roughly a second of CPU time a frame, and the frame
   paced by one thread doing sync. The design goal is narrow: remove the second copy of memory, then
   make what is left (descriptor records, textures, pipelines) cheap.
2. **The GPU is not idle on this card.** About half of a 98 ms frame the card is busy. How much of that
   is the title's own drawing and how much is the old design's extra passes is **not measured**. If the
   title's drawing alone needs 40 ms here, no CPU-side design reaches 30 frames a second on this card.
   This is the first thing the replay must measure (`docs/roadmap.md`, M3).

## 3. Process layout

```
+----------------------------- one Wine process -----------------------------+
|  Windows side (PE)                      |  Linux side (same address space) |
|                                         |                                  |
|  title.exe  (unchanged x86-64)          |                                  |
|     |  console API calls                |                                  |
|  loader + console APIs                  |                                  |
|  (vendored from VIctory)                |                                  |
|     |  graphics object tables           |                                  |
|  tessera-shim                           |   tessera-native (Wine unix lib) |
|   - object tables (508 slots known)     |    - owns the Vulkan device      |
|   - appends call records  ------------- | -> - pool: the "physical pages"  |
|   - memory calls (map/unmap pages) ---- | -> - translate workers           |
|                                         |    - submit thread, present      |
+-----------------------------------------+----------------------------------+
                                                     |
                                    tessera-render (plain Rust library)
                                                     |
                     also used, with no Wine and no game, by  tessera-replay
```

- **tessera-shim** (Windows side) is what the title talks to. It does as little as possible per call.
- **tessera-native** is a Linux library loaded into the Wine process. Measured: a C library loaded this
  way maps driver memory at chosen addresses and Windows calls on that memory still work
  (`experiments/memory-export`). Whether a Rust library can be loaded the same way, and what a call
  across costs: `docs/research/04-native-renderer-mechanics.md`.
- **tessera-render** holds the renderer itself and knows nothing about Wine. The offline replay tool
  links the same library, so what is measured offline is the code the game runs.

## 4. Crates

| Crate | Side | What it holds |
|---|---|---|
| `tessera-proto` | both (`no_std`, `repr(C)`) | call record layouts, ring layout, object ids, the trace format |
| `tessera-pool` | Linux | the page pool: driver allocations, piece mapping, page table, classes |
| `tessera-shaders` | Linux | console shader to SPIR-V (VIctory's translator, then dxil-spirv), disk cache |
| `tessera-render` | Linux | Vulkan renderer: lists to commands, descriptors, textures, pipelines, submit |
| `tessera-native` | Linux (`cdylib`) | the Wine unix library: entry table, threads, glue to pool and render |
| `tessera-shim` | Windows | D3D12.X object tables, record writers, memory calls, the symbols the console-API crate expects |
| `tessera-replay` | Linux (binary) | plays a recorded trace through `tessera-render`; timing, image dump |
| `tessera-trace` | Linux (binary) | inspects and checks trace files |
| `vendor/victory-*` | as in VIctory | loader, console APIs, shader translator, formats (GPL-3.0-or-later) |

## 5. Memory

### 5.1 The pool

The console has one pool of physical pages of 64 KiB. The title allocates pages, maps them at addresses
of its choice, sometimes the same page at two addresses, and both CPU and GPU see them.

tessera's pool is the same thing made of Vulkan allocations:

- A **page** is 64 KiB at a fixed offset of a driver allocation.
- **Mapping** a page at a title address is one Linux mapping of that offset at that address. Measured:
  2.5 us each and coherent both ways: 16,384 of them plus an alias in 1 GiB natively, 4,097 in
  256 MiB inside Wine.
  The other way Vulkan offers (a placed map) cannot map part of an allocation on this driver
  (`memoryMapRangePlaced` is false; `experiments/vk-placed-map`), so it is not used.
- The GPU reaches the same bytes through a Vulkan buffer bound to the same allocation.

### 5.2 Two classes of page

Measured on this machine (`experiments/memory-export`):

| Class | Backing | CPU write | CPU read | GPU copy |
|---|---|---|---|---|
| **V** | video memory the CPU can map | 4.1 GB/s | 0.009 GB/s | 55 to 216 GB/s |
| **S** | the driver's system memory | 6.8 GB/s | 4.3 GB/s | 14 GB/s |

A page in the wrong class is a disaster in one direction or the other. The rule:

- **Every page starts in S.** S is correct for any use. It is not free: VIctory's GPU reads copies that
  sit in video memory, and GPU copies out of S ran at 14 GB/s against 55 to 216 out of V. Other projects
  report GPU time rising when draws read system memory (sourced in `docs/knowledge/02-ruled-out.md`).
  What S costs real draws on this card is unmeasured and is part of the M3 gate.
- Memory the renderer itself reads on the CPU stays in S whatever the title does with it. Descriptor
  heaps are the case measured: with heap pages in V the per-submission compare cost 9.2 ms a frame in
  the replay, against 0.013 ms in S.
- A page goes to **V** only when its allocation is known to be written and not read by the CPU. The
  console has the same split and the title declares it (write-combined graphics memory); whether the
  title keeps to its own declaration is the first open question (`docs/knowledge/05-open-questions.md`).
- The class is a property of the allocation, chosen when it is made. Moving a page later means a copy
  and a remap, and is a tool for tuning, not for the frame.

### 5.3 From a title address to a GPU address

The title hands the GPU plain addresses. A range of addresses that is contiguous for the title may be
made of pages that are scattered in the pool.

**Decided: a sparse Vulkan buffer mirrors the title's address range.** Each time the title maps a page,
the same pool page is bound at the same offset of the sparse buffer. The GPU then has the title's own
page table, and any address range is contiguous for it. This is what the console does.

Measured (`experiments/sparse-mirror`, both classes, three runs each; no validation layer is installed,
so "the driver accepts it and the data is right" is what is shown, not that the calls are valid by the
letter of the specification):

| | Result |
|---|---|
| Exported pool memory bound to a sparse buffer, 64 KiB granularity | accepted |
| 16,385 shuffled binds, one page bound twice; GPU copy and a compute shader read in title order | 0 pages wrong |
| GPU writes through the sparse buffer seen by the CPU through its mappings | yes |
| Largest sparse buffer that creates | 16 TiB (64 TiB fails) |
| A read of an unbound range | zeros, no fault |
| One bind, through the pool crate | 13 to 42 us |
| 256 binds in one call / 4,096, residency on | about 2.5 ms / 180 to 200 ms (45 to 50 us a page) |
| The same without residency (only valid if no page the GPU touches is unbound) | about half |
| All 163,840 pages of a 10 GiB pool | 8.2 s |
| A submission copying 64 KiB, 16,385 binds alive | 43 to 44 us, same as without sparse |
| Bulk copy out of the sparse buffer against a plain buffer | class V: 70 against 216 GB/s; class S: 14 both |

What follows from the numbers:

- The title's address range has holes, so the mirror needs the residency flag, and a bind costs 45 to
  50 us a page, not the 22 us the first experiment measured without it.
- Ordinary frames (the title makes about 54 maps and 58 unmaps) cost a few milliseconds of binds.
- Where the time goes (`experiments/sparse-queue`): each scattered page is one kernel call, two when
  the buffer has both the residency flag and shader usage on this driver; about 49 us. Adjacent pages
  merge: 4,096 adjacent pages take 0.6 ms. User-space time is negligible.
- **Binding is lazy** (pool option, `MirrorOptions::recommended`): mapping a page queues no bind; a page
  is bound when a draw first names a range that holds it, on the driver's sparse-only queue, and is
  never unbound (a stale bind is harmless until the pool page is reused, and then it is rebound).
  Measured cost until the draw may run: an ordinary frame (54 maps, 58 unmaps, 36 new pages read)
  about 5 ms; a burst of 4,736 mapping changes about 18 ms when the draws read 64 pages, against 238 ms
  with eager binds. Most of the 18 ms is the mapping calls themselves.
- What remains: a frame whose draws read hundreds of never-bound scattered pages. 512 such pages cost
  56 ms, thousands 125 to 240 ms. For those a copy into a scratch buffer is cheaper than a bind
  (2.4 ms for 512 pages from class S), so the renderer copies when a frame's cold pages pass a
  threshold and lets paced background binds catch up. How many cold pages real frames read is unknown
  until a trace is replayed.
- A second queue alone does not protect drawing: submissions slowed from 0.42 ms to 13 ms while binds
  streamed on another queue. Pacing does (16 binds per millisecond kept submissions near 1 ms).
- Draws through the mirror are measured (`crates/tessera-pool/tests/draw.rs`): vertex and index data on
  512 scattered pages in 10 chunks draws the expected pixels, in both classes. 5,000 small indexed draws
  cost 0.44 ms of GPU time from class S and 0.29 ms from class V, the same through the mirror as
  through a plain buffer. The scene is tiny triangles: it shows per-draw overhead, not heavy vertex
  traffic.
- A use right after a bind without waiting showed no stale data in 300 tries; the specification still
  asks for the wait, so the pool chains a semaphore from each bind flush to the next submission.
- The design needs the sparse binding and residency features and a queue that can bind sparse memory.

**Fallback, measured in the same experiment:** pages allocated together are contiguous in the pool, and a
range that crosses runs is copied to a scratch buffer for that draw. A GPU copy of 64 scattered pages
(4 MiB) takes 0.4 ms from class S and 1.4 ms from class V. A CPU copy from class V is unusable (167 ms).

The pool keeps a page table (title address to pool offset) either way.

**Size.** Measured (`experiments/pool-scale`): one allocation of 10 GiB of class S and one of 9 GiB of
class V succeed, export and map whole, although the driver reports a limit of 4 GiB per allocation and
per buffer. The pool is built from chunks of at most 4 GiB anyway, so it does not lean on a limit
the driver happens not to enforce; a run of pages cannot cross a chunk, so one title allocation above
about 4 GiB is split. The pool crate at 10 GiB from three chunks: 0.54 s to map every page, 8.2 s to
bind them all, coherent both ways on the pages sampled (one run). 163,840 shuffled pieces map in 0.45 s (2.75 us each) with no
failures; the process then has about 164,000 mappings, so the kernel's `vm.max_map_count` must be well
above its usual default of 65,530 (it is 1,048,576 here). With everything mapped, a submission still
costs 43 to 45 us, a remap about 5 us, and a protection change 2 us (4 to 5 us while another thread
maps and unmaps). Not measured: 10 GiB of pinned system memory beside the game's own use.

### 5.4 What still needs care

Sharing memory removes the copies for buffers. Three things remain:

- **Textures.** Title memory holds textures in the console's tiled layout; the GPU needs them in its own.
  A texture is converted when it is first used and again when its pages change. Change detection is
  needed only for texture pages, not for all memory. First version: convert on the CPU with VIctory's
  format code. Later: a compute pass that reads the pool directly.
- **Images the GPU writes and the CPU reads** (a render target whose memory the title reads). The image
  is the truth; its pages are made no-access and filled on the first touch. Measured: protection on
  pool pages works under Wine, and natively a protection change on a 10 GiB pool costs 2 us (4 to 5 us
  under mapping churn). Under Wine the old design measured far worse for its own pages (about 34 us a
  change, 230 us a fault with another thread changing the address space); pool pages are changed by a
  direct Linux call from the native side, not through Wine, and that path is unmeasured inside Wine.
  How often the title reads such memory is not measured either.
- **Calls into the system on pool memory.** Measured inside Wine (`crates/tessera-native/tests/wine`):
  `ReadFile` into a piece works; `VirtualQuery` answers "committed, read-write, private";
  `VirtualProtect` reaches the pieces and they survive. **Decommit and release destroy the pieces:**
  Wine puts empty memory over the range, the CPU then reads zeros while the GPU still sees the old
  bytes. So the shim must take every free and decommit of pool memory itself and never pass one to
  Wine. The pool has an unmap mode that forgets a mapping without touching the address space, for the
  case where Wine has already replaced it.

### 5.5 Memory that is not physical pages

The GPU does not read only memory the title mapped from physical pages. In VIctory's own census the
title's buffers sat partly in ordinary committed memory (286 of 1,025 MB at one point), and descriptor
heaps and upload blocks are allocated by the emulator. On the console all of it is the same memory.

Decided: **every allocation the title gets through the console's memory calls is pool memory**, class
S, whether or not it asked for graphics memory, and so is everything the shim allocates for the title
(descriptor heaps, command memory). Memory Wine itself gives the title (its image, stacks, its C
runtime heap if that does not sit on the console calls) is not, and a GPU read of such memory needs a
copy. How much of that there is: unmeasured; the trace records it under ids of its own so the replay
can count it.

## 6. Graphics calls

### 6.1 The shim

The title calls methods through tables of function pointers. The privately kept census lists all
508 slots across the 16 interfaces; VIctory fills 253 and the title is not known to need more.

A shim method does three things at most: checks nothing it does not have to, appends a fixed-layout
record to the list's buffer, returns. No locks, no lookups, no host calls. Objects the title reads
directly (the fence value, list fields its inlined code tests) are laid out as it expects
(`docs/research/03-loader-hle-seams.md`, section 2).

### 6.2 Hand-off to the Linux side

Measured inside Wine (`experiments/rust-unixlib`, one to three runs each): a call from the Windows side
into the Linux library and back costs 6.9 ns, a trivial Win32 call 1.6 ns, a push of one 64-byte record
into a ring 29 to 43 ns, and waking a sleeping native thread 6 to 52 us (two runs that disagree; cause
not found).

So:

- Recording stays on the Windows side, in a buffer that belongs to the list. No crossing per call.
- A crossing happens once per batch: when the title submits lists, presents, signals or waits on a
  fence, or changes page mappings. It is a plain call into the Linux library, which is cheap, and the
  library queues the batch for its own threads.
- Native threads that must react quickly do not sleep between batches of one frame.

### 6.3 Translation

Worker threads on the Linux side turn each submitted list into Vulkan commands, lists in parallel, then
a submit thread hands them to the GPU in the title's order. (As built today the replay translates on
one thread and waits for each submission; workers only build pipelines. Parallel translation and
overlap with the GPU are design, not yet code.) The renderer adds no wait of its own for
the GPU: the CPU prepares frame N+1 while the GPU draws frame N. Waits the title asks for stay (fences,
frame events, its wait at present), and a CPU read of memory the GPU is still writing must wait for
that write; the old notes show the title does this for some data (ocean maps).

### 6.4 Descriptors

The title writes descriptor records into heap memory itself and copies them with plain memory copies.
The heap memory is pool memory, so the GPU can see it too.

The translator's shaders index one big array by position in the console heap
(`docs/research/02-shader-reuse.md`, section 3). So the host needs, for each console heap slot, the
matching host descriptor:

- **First version:** before each submission, compare the console heap's records with the last seen copy
  and rewrite the host descriptors that changed. No faults are needed to see the changes.
- **Later, if that costs:** let the shader read the record from the heap itself and index a global array
  with the handle inside it. No CPU work at all; needs a change in the translator's emitter.

The host side uses a descriptor buffer (`VK_EXT_descriptor_buffer`): descriptors are plain memory the
renderer writes. The layout is fixed by `crates/tessera-shaders/src/layout.rs`:

- Eight descriptor sets, one per kind of thing a shader can find in the heap (sampled image, texel
  buffers, sampler, storage image, uniform buffer, raw and structured buffers), all laid over one
  region of the descriptor buffer through mutable descriptor types. A host slot is 64 bytes on this
  driver; the slot index is the console heap offset divided by 32.
- A ninth set for samplers built into the shader and a tenth for three slots the translator reserves.
- Per-draw constants and the addresses of directly bound buffers travel in push constants: 256 bytes,
  fully used (8 buffer addresses, 24 words of constants for each of two stage groups; a compute
  shader has no pixel group and may use all 48 words, `Layout::COMPUTE_USER_DATA_WORDS`; the dump's
  shaders use at most 4 and 20).

Fallback: one large update-after-bind descriptor set, untried.

What a "descriptor record" is depends on who wrote it. Under VIctory the records in the heap are
12-byte tokens VIctory's own shim wrote, naming an entry of its view table, not the console's records.
tessera's shim writes the heap too, so it chooses its own encoding; the trace records VIctory's table
so a replay can rebuild views (`docs/trace-format.md`).

This work moves to the native side; it does not vanish. In VIctory at 5,850 draws it was about 500,000
slots looked at and 23,000 new records turned into host descriptors a frame, 35 to 46 ms over all
threads, most of it in making the host descriptor (decode the record, find or create the view). The
new shape must do the same making; its cost is unmeasured until the replay runs.

### 6.5 Shaders and pipelines

Console shader container, then VIctory's translator (builds and passes its 209 tests on Linux as is),
then DXIL, then dxil-spirv through its C API, then SPIR-V. Results are cached on disk by content hash,
outside the tree. Pipelines compile on worker threads; a draw whose pipeline is not ready is counted,
never silently dropped.

Measured (`crates/tessera-shaders`, dxil-spirv at commit 4096eb8, kept and built outside the tree):

| | Result |
|---|---|
| The 1,667 host shaders VIctory had dumped, converted with our layout | 1,667 convert, 1,667 pass `spirv-val` |
| Pipelines the driver accepts from them | 845 of 845 compute, 149 of 149 vertex, 521 of 521 pixel (with a stand-in vertex shader), 148 of 148 mesh |
| Shaders of our own, written in the console's shader code, run on the GPU | a compute shader finds its buffer at six heap slots and writes right results; 64 threads right; a vertex and pixel pair fills 4,096 pixels with the colour from its constants |

"Accepts" is the driver not refusing; no validation layer is installed. Not run: anything using the
built-in sampler set, the reserved slots or buffers bound by address; a real vertex-to-pixel pair of
the title; the four geometry shaders; the generated geometry shader for rectangle lists.

The shaders need these of the device: buffer device addresses, 64-bit integers, mesh shaders,
subgroup size control (266 compute shaders need 32, 147 need 64), and one AMD vertex-parameter
extension (3 shaders).

Known gaps carried over: about 195 of 25,790 programs do not translate, and 65 compute programs that
drive face animation translate wrongly (`docs/knowledge/04-the-title.md`).

### 6.6 Presentation

- **Offline replay** needs no window: it renders to an image and writes it out.
- **The game:** Wine keeps the window. First choice: the Windows side owns a swapchain through Wine's
  Vulkan layer and the native renderer shares its final image with it, the way buffers were shared in
  `experiments/memory-export`. Not tested: sharing an image, and what the extra copy costs.
- **Fallback, proven as a plain program:** the native side opens its own Wayland surface and swapchain
  with no toolkit (`experiments/wayland-vk-swapchain`: 120 frames presented; that pixels were visible
  was not confirmed). The prefix here runs Wine's X11 driver, so this would be a second window.

## 7. Recording and replay

The first thing built is the way to measure everything else.

- **Trace format** (`docs/trace-format.md`, implemented in `tessera-proto`): console-level. One
  append-only file of checksummed chunks: the title's calls with their arguments (93 call kinds with
  typed layouts), title addresses verbatim, page mappings and their changes, console shader containers
  by hash, object and view definitions, and memory as a starting state plus changes in 4 KiB pieces.
  The starting state cannot be worked out from the calls alone (the GPU reads memory no call names),
  so the recorder takes what VIctory itself would send to the card and says so in the header.
- **Recorder:** a diagnostics-only module in a patched copy of the whole VIctory tree, kept outside this
  repository's workspace (`recorder/` holds the patch, not the tree). Its hook sites are in VIctory's GPU
  crate, where its thin list recording already stores the title's calls, and in the memory module of
  its console-API crate, where page numbers and mappings live. VIctory's own recorder is not reused: it records after
  translation, at the host D3D12 level, and has never been run here
  (`docs/research/01-victory-replay.md`).
- **Replay:** `tessera-replay` rebuilds the pool from the snapshot, replays the calls through
  `tessera-render`, reports time per stage and writes the image.

Traces hold game data. They live under `TESSERA_DATA_DIR`, never in the tree.

## 8. Language and tools

- **Rust** for everything that ships, both sides. The parts kept from VIctory are Rust, so they link
  without a foreign-function layer; the record layouts are shared as one `no_std` crate by both sides.
- **C** only in `experiments/`, where a test is easier to trust when it is fifty lines with no build
  system.
- **Vulkan through `ash`**: raw access to every extension the design leans on (external memory, sparse
  binding, descriptor buffers, mesh shaders). A safe wrapper would hide exactly those.
- Linux side builds for `x86_64-unknown-linux-gnu` with the system Rust.
- Windows side builds as VIctory does today: the MSVC target through cargo-xwin, with the toolchain kept
  in `<work>`. The system Rust cannot build Windows programs (no standard library for that target
  is installed, and a downloaded one was refused by the compiler; `docs/research/04`).
- Licence: GPL-3.0-or-later, the licence of the code it vendors.

## 9. What is proven, what is not

| Claim | State |
|---|---|
| Driver memory maps in 64 KiB pieces at chosen addresses, with aliases, coherent both ways | measured, native and in Wine |
| Cost per submission stays flat with such memory | measured, native (43 us) |
| Windows file reads and protection work on it under Wine | measured; protection costs 2 us a page there, a fault round trip 7 us |
| Wine's decommit and release leave pool memory alone | no: they destroy the pieces; the shim must take those calls |
| VIctory's shader translator runs on Linux | measured (209 tests pass) |
| Its DXIL converts to SPIR-V the driver accepts | measured: 1,667 of 1,667 |
| Translated shaders run right on the GPU | measured for small programs of our own; none of the title's |
| A Rust library loads into Wine as a unix library; native threads run there | measured (`experiments/rust-unixlib`) |
| A sparse buffer mirrors the title's address space on this driver | measured: copies, a compute shader and indexed draws, native and inside Wine |
| Bursts of mapping changes do not stall the frame | mostly: 18 ms for 4,736 changes with lazy binds; frames reading hundreds of new scattered pages still stall unless copied |
| The pool holds at the title's size (10 GiB, 163,840 pieces) | measured natively with the pool crate; inside Wine at 4,096 pieces; not beside the game |
| Which title allocations the CPU reads back | not measured |
| A recorded frame draws correctly through the new renderer | not built |
| The replay renderer draws traces end to end | measured on four synthetic scenes of our own, pixel-exact |
| CPU cost of the new path per call | measured on a synthetic frame of 48,034 calls and 6,000 draws: 9.3 ms over all threads (0.18 us a call), descriptor compare 0.013 ms; VIctory: 430 to 560 ms for about 50,000 calls. Trivial draws, one shader pair, no textures: it shows bookkeeping cost only |
| How long the title's own drawing takes on this card | not measured. Upper-side readings only: under about 50 ms in run 57, under 70 ms in an old capture (`docs/research/05`) |
| The new shape is faster than 98 ms a frame | not measured; this is what milestone 3 decides |

## 10. Known debts in the code (2026-11-28)

- The pool cannot be handed a device made by the renderer; the renderer wraps its device in the pool's
  structure through a mirrored field list (`tessera-render/src/device.rs`, marked `// shortcut:`). It
  needs a real constructor in `tessera-pool`.
- Pool buffers are created without the device-address usage, and the renderer asks for their addresses
  anyway. The driver answers; the specification does not allow it.
- With a replay address offset (when the title's exact addresses are taken in the replay process),
  pointers stored inside title memory are not rewritten.
- View descriptions and pipeline state layouts in the trace are checked only against synthetic scenes.
- The recorder (`recorder/`) is built and has never met the game.
