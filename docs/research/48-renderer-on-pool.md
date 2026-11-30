# 48. Live renderer on the shared pool

## One live world, two kinds of backing

**Code** (`crates/tessera-native/src/lib.rs:118–159,545–589`, `crates/tessera-render/src/live.rs:491–515`). Native can
already pass the bridge's `Arc<Pool>` and Vulkan device through `LIVE_USE_POOL` to `cfg.pool`. The facade's live
connect never sets that flag (`vendor/victory-gpu-facade/src/device.rs:56–67`). `World::new_live` sets up `LiveMem`
and a private offset mirror. `World::with_pool` uses title addresses, installs no `LiveMem`, and has empty page
records. Its `read()` only recognizes real pages in those records (`crates/tessera-render/src/world.rs:16–30,519–585,1160–1179`).

**Guess.** Use one native library instance and create the shared pool on the renderer-capable device before the first
overlay and `LIVE_INIT`, with surface support if requested. Pass the source to `World::with_pool` and keep live mode,
submission/present generations and the fallback stage. Agree on a fixed mirror covering the full supported live range,
including copy-only addresses. The default live base is 64 KiB (`crates/tessera-shim/src/unix.rs:75–108`), below pool1's
4 GiB mirror base (measured in pool1, `docs/STATE.md:652–658`). Keep the overlay aperture separately bounded if needed.

## Mapping changes and CPU reads

**Code** (`crates/tessera-pool/src/batch.rs:337–379`, `crates/tessera-pool/src/lib.rs:569–583`). The pool already
records CPU slot → `(class, page)` and exposes an epoch. **Sourced (33 §§2–4).** The bridge keys the page by
`(section, index)`, overlays after Wine shows the view, forgets before Wine unmaps, and forgets remaining views
at section teardown before freeing the run. The batch map enters the pool table before the bridge finishes seeding.

**Guess.** Expose a committed overlay lookup alongside the pool table, keyed by 64 KiB title slot, with page identity
and allocation generation. Start the change at the remapping notice, and publish once per batch after map and seed.
Mark touched ranges in transition before replacement and remove overlay entries before unshow or release. A reader
retries a transitioning range. Publish the Wine view or hole after the change. Section gone removes remaining aliases
and defers recycling. A prevalidation refusal leaves Wine backing. A destructive failure needs explicit recovery.
Read the current map on attach. Use its epoch and changed ranges to invalidate coverage, hashes, skip predictions and stamps.
Cost target is one publication and epoch bump per committed batch, O(changed slots) metadata and O(remaining aliases)
at section teardown. Classify named ranges under one read per batch of lookups, with no syscall or whole-table scan.

**Measured (pool1, note 45 command and `docs/STATE.md:652–669`).** The bridge saw 10,710 mismatches in 10,710
all-zero seed checks through Wine's process-memory APIs, without isolating write from read-back. **Guess (34 §2.3).**
Treat `process_vm_readv` as unable to read dma-buf pool pages. Pool1 did not call it in the renderer. The current
fallback to `/proc/self/mem` only handles permission or syscall errors (`crates/tessera-render/src/world.rs:299–329`).

**Guess.** Split each request at backing changes before `stage()` checks coverage, predicts skips or forms read/hash
runs. Pooled slots bypass that work and get zero staged bytes. Wine slots retain read/hash/copy, including partial and
unreadable handling. A slot returning to Wine forces a fresh read even within the same submission or present.
For `read`, `read_lenient`, `for_each_part`, `read_title`, and presence/write checks, resolve the same backing.
`read_title` can keep its direct-to-output fast path on Wine spans (movie planes).
Read pooled bytes through a stable CPU alias of the pool page and copied bytes through renderer-owned storage.
Use scoped reads with a page lease and a bounded scratch gather when a decoder needs a contiguous mixed span.
The current `read()` returns a borrowed contiguous slice and assumes stable pages (`crates/tessera-render/src/world.rs:1158–1289`).
Return an unknown content stamp for pooled slots so descriptor comparison still inspects bytes after CPU/GPU or alias
writes. Keep descriptor translation, texture hashes/conversion and movie uploads (`crates/tessera-render/src/descriptors.rs:297`,
`crates/tessera-render/src/textures.rs:451–483,538–569`).

## Sparse binds and ordering

**Guess.** Use one sparse buffer at `title_va - mirror_base` for both kinds, so mixed ranges and embedded pointers
work. Derive BDA from the actual mirror base. A pooled slot binds the same allocation and offset as its CPU alias.
A copied slot uses a GPU-only sparse bind to a private staged page, mapped on the CPU only in renderer-owned backing.
Split the GPU bind table from CPU mapping ownership. Otherwise the current `map_host`/`unmap_host` would replace the
title's mapping (`crates/tessera-render/src/world.rs:1016–1029,1333–1366`). On a hole, unbind any old resident page
before it can be read or reused. Current lazy `ensure_bound` skips missing slots, and recommended `skip_unbinds`
retains old bindings (`crates/tessera-pool/src/lib.rs:893–935`, `crates/tessera-pool/src/mirror.rs:47–51,169–189`).

**Guess (31 §3.4 and step B).** Resolve CPU reads and GPU uses against the same mapping generation. Start with a
read lease from capture through queue handoff, excluding overlapping map transitions. Release the lease at submit.
Keep old sparse bindings and allocations alive until the last using submission retires.
Only the renderer flushes binds.
With today's per-submit fence, retire before the next rebind. With overlap, wait on the last-use timeline serial before
rebinding and defer reuse. The new submit waits for its bind semaphore (`crates/tessera-render/src/submit.rs:519–527,590–608`).
Ensure all GPU-reachable slots, including ranges reached through descriptors and indirect addresses. Time cold binds,
rebinds, publication and gate waits separately. Keep GPU retirement waits off the HLE mapping lock.

**Guess.** Require title producer writes to happen before the shim's queue handoff and native `vkQueueSubmit`.
The current synchronous handoff releases the title at submit, while the engine waits for completion (`crates/tessera-render/src/live.rs:17–20`).
A title may overwrite copied inputs after that return today. Shared input must stay valid through last GPU use, including
other aliases and worker writes. Start with title release at the fence for shared batches and verify the worker ownership
contract. Where the title cannot obey it, exclude that range from overlay or retain an explicit submission snapshot.
Verify class S dma-buf coherency on this driver before enabling sharing. Class S requests cached, host-visible memory
(`crates/tessera-pool/src/lib.rs:372–377`). Use coherent memory with proven dma-buf semantics or explicit supported
cache maintenance. Queue submit orders prior host writes. Use a GPU-write → host-read dependency before signalling
completion, then publish title fences/wakes after retirement. [Vulkan synchronization](https://docs.vulkan.org/spec/latest/chapters/synchronization.html)

## GPU writes and budget

**Guess.** Real buffer writes (UAV stores, copies and fills) to pooled slots become visible at every title alias after
synchronization. Independent CPU stores stop clobbering GPU output on the rest of a 64 KiB page. Title consumers of
buffer results can start working. Ordinary copied slots still have no copy-back. Image-backed render targets and
queries need their own resolve/write paths. Memory waits are still ignored. Audit bottom-of-pipe stores before enabling
writes. The renderer fills the mirror and the shim also replays stores at completion, including timestamps and wakes.
On shared backing, give each store one owner with the required timing (`crates/tessera-render/src/lists.rs:913–935,2457–2509`,
`crates/tessera-shim/src/queue.rs:189–197,251–299,349–365`). **Sourced (34 §1).** DirectStorage page lists write Wine's
section view, including unshown pages. Keep those sections on Wine until writes and last-unshow/re-show preserve the
authoritative bytes. Mixed Wine/pool aliases of one physical page need that same ownership rule.

**Measured (pool1, note 45 command and sampler, `docs/STATE.md:652–673`).** A 7 GiB class S pool showed 3.54 GB of
views on pool pages and 11.86 GB on Wine. MemAvailable fell from 21 to 7.5 GB with the null renderer. Scope peak was
11.8 GB and end shmem 6.9 GB. 302,252 overlay refusals were `unknown_section` after a section allocation failed.
**Code** (`crates/tessera-pool/src/lib.rs:49,400–403,448–475,603–624`). A section run must fit one chunk, so a larger
total can still fail. **Sourced (34 §§4,6).** Wine section pages survive overlay and RSS can miss the pool. The native
mapping benchmark gives about 2.75 µs/page for overlay and up to 3.5 µs/page for unmap. Seeding moves 64 KiB per new page.
**Guess.** Budget allocated chunks, retained Wine shmem, fallback pages, metadata and images together. Reserve capacity
for fallback first, cap overlay admission and measure headroom before growing chunks. Track MemAvailable, swap/pressure,
cgroup shmem/OOM, GTT/VRAM, map count and section run failures. Log the requested run and largest free run. Count named
pooled/fallback bytes, skipped reads and staging/bind/wait costs as per-present deltas by site.
**Sourced (34 §3.4, 38).** Note 31's 167–260 ms figure was cumulative, and mapped bytes alone cannot predict savings.

## Steps and falsifiers

1. **Guess.** Wire shared startup and the full mirror window. Fake-dispatch test fails on a second pool/device,
   a missing surface flag, or a copy-only address outside the window.
2. **Guess.** Publish seeded overlay transitions. Fake bridge test fails on early publication, stale aliases after unshow/section gone,
   or lost bytes on re-show or failed batches. One exported-page probe separates direct seed/read-back from `process_vm_readv`.
3. **Guess.** Make `World` route mixed spans. Synthetic test fails if the fake `TitleSource` sees a pooled byte,
   a mixed descriptor or movie read is wrong, or a same-present remap serves stale fallback.
4. **Guess.** Bind both kinds in one mirror. Synthetic card copy across both kinds fails on bad bytes, a changed Wine mapping, or stale data through a hole.
5. **Guess.** Tie capture, rebind and reuse to retirement. Assert note 31's in-flight rebind test against early reuse, then check both submissions' bytes.
6. **Guess.** Order CPU and GPU accesses. Synthetic round trip fails if a post-handoff overwrite corrupts the first GPU read or a title alias sees stale post-fence data.
7. **Guess.** Assign one owner per bottom-of-pipe store. Completion test fails on duplicate writes/wakes, early visibility, or a wrong timestamp.
8. **Guess.** Cap admission and instrument the budget. A small-pool test fails if an overlay consumes the fallback reserve or an over-budget section loses its Wine backing.
9. **Guess.** After synthetic checks, compare authorized short copy-only and hybrid runs at matching draws/dispatches. Disable overlays at startup for the copy baseline.
   Reject any staged pooled byte, wrong input or picture, steady bind plus bind-wait above ~2 ms (31 step B), or headroom loss/swap pressure beyond budget.
   Run one GPU test at a time and check the kernel log after each. The live runs require the user's go.
