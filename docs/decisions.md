# Decisions

Each entry: what was decided, why, what was turned down, and what observation would prove it wrong.
Dated 2026-11-28 unless marked. Change an entry by adding a dated note under it, not by rewriting it.

## D1. A new codebase, not a rebase of VIctory

- **Decided:** tessera is its own repository with its own architecture. Parts of VIctory are vendored as
  libraries.
- **Why:** VIctory's cost is its design (two copies of memory kept in step). The one run that skipped
  part of that sync was up to 2 to 3 times faster with a broken picture, and the notes call even that
  figure inflated. Our VIctory tree is a stack of uncommitted experiments that upstream changes no
  longer apply to.
- **Turned down:** porting upstream pull requests onto our tree; waiting for upstream's own rework.
- **Wrong if:** the replay of a recorded frame (milestone 3) shows either that the title's own drawing
  takes most of the old frame time on this card, so the CPU side was never the limit here, or that the
  new CPU path is not clearly cheaper than VIctory's for the same calls. There is no VIctory timing of
  the same recorded frame, so the comparison is against VIctory's live figures at the same draw count,
  with CPU time per call as the like-for-like measure.

## D2. Linux only

- **Decided:** no Windows target, no portability layer for one.
- **Why:** the memory model (driver memory mapped in pieces at chosen addresses, with aliases) exists on
  Linux and has no Windows equivalent. The user does not need Windows.
- **Turned down:** one design with a copying backend for Windows and a sharing backend for Linux. It
  would keep the old design's machinery alive in the core.
- **Wrong if:** never by measurement; this is a scope choice.

## D3. The title stays a Wine process

- **Decided:** the title, the loader and the console APIs run as a Windows process under Wine, as today.
- **Why:** the title needs a large Windows API surface that Wine already supplies. Measured: Linux code
  loaded into that process can map driver memory and run its own threads there.
- **Turned down:** a native Linux process with our own Windows API layer (the nativ64 approach): months
  of work unrelated to the frame-time problem.
- **Wrong if:** Wine's own bookkeeping breaks on pool memory in a way the shim cannot answer for (open:
  `VirtualFree` and decommit over pieces).
- **Note, 2026-11-28 (later):** measured: decommit and release through Wine destroy the pieces, while
  protection changes pass through unharmed. The shim cannot answer for it after the fact; it must take
  every free and decommit of pool memory itself. The decision stands on that condition.

## D4. The renderer is native Linux code using Vulkan directly

- **Decided:** no D3D12 on the host side, so no vkd3d-proton and none of Wine's Vulkan layer in the
  renderer's path. The renderer is a Linux library inside the Wine process.
- **Why:** it owns its Vulkan device, so it can export, map and bind memory freely. Three Wine-specific
  problems recorded in the notes (pipeline library, shader compiler for indirect arguments, write-watched
  memory read as zeros) do not exist on this path. It brings its own untested ones: presenting into the
  Wine window, Wine freeing or decommitting address space under mapped pieces, and native threads in a
  Wine process beyond a toy test.
- **Turned down:** staying on D3D12 through vkd3d-proton and reaching its Vulkan device through its
  interop interface. It keeps a translation layer we do not control between us and the memory.
- **Wrong if:** presenting to the Wine window from a native device turns out not to be possible at an
  acceptable cost (then: the native side's own window, proven as a plain program).

## D5. One pool of 64 KiB pages on driver memory, in two classes

- **Decided:** as `docs/architecture.md` section 5. Pieces are mapped with the exported file descriptor
  and `mmap`. Every page starts in class S (the driver's system memory); class V (video memory) is for
  allocations known to be write-only for the CPU.
- **Why:** measured numbers in `experiments/memory-export`. S-first because a wrong V costs 9 MB/s reads.
  S has its own cost, GPU reads over the bus, unmeasured for real draws. One allocation and one buffer
  are capped at 4 GiB on this driver, so the pool is several of each.
- **Turned down:** importing the title's own memory into the GPU (measured in the old notes: cost per
  submission grows with the number of imports, to 19 ms at 1,024); placed maps (cannot map part of an
  allocation on this driver).
- **Wrong if:** the pool does not hold at the title's size, or GPU reads of class S memory during real
  draws are far slower than the 14 GB/s that copies show (others report 0.3 to 0.4 GB/s for scattered
  reads of imported memory; ours is driver memory, unmeasured).

## D6. Record on the Windows side, cross once per batch

- **Decided:** shim methods append records to per-list buffers. One call into the Linux library per
  submission, present, fence operation or mapping change.
- **Why:** measured: a crossing is 6.9 ns, so crossing is not the cost; a ring record is 29 to 43 ns and
  waking a sleeping thread 6 to 52 us. Batches keep the title's threads out of the renderer entirely.
- **Turned down:** a crossing per graphics call (cheap, but it would put renderer work on the title's
  threads); a ring record per call.
- **Wrong if:** the title depends on a side effect of a call being visible before the batch crosses
  (handled case by case: such calls cross at once).
- **Note, 2026-11-28 (evening):** first reading of the cost: a synthetic frame of 48,034 recorded calls
  decodes and translates in 9.3 ms on one thread, 0.18 us a call.

## D7. Shaders: VIctory's translator, then dxil-spirv

- **Decided:** vendor `victory-shader` unchanged; convert its DXIL with dxil-spirv through a small
  `-sys` crate over its C API; cache SPIR-V on disk by content hash.
- **Why:** measured: the translator builds and passes 209 tests on Linux with no other VIctory crate;
  1,665 of 1,667 dumped shaders convert, the other two are fixed one commit upstream. Decoding the
  console's shader code is the hardest-won part of VIctory and unrelated to its speed problem.
- **Turned down for now:** a SPIR-V emitter inside the translator (a guess of 15,000 to 20,000 lines).
  Revisit after a first frame, when it is known how much the detour through DXIL costs.
- **Wrong if:** converted shaders misbehave on the GPU in ways the DXIL did not (nothing converted has
  been run yet).
- **Note, 2026-11-28 (later):** with dxil-spirv at 4096eb8 all 1,667 dumped shaders convert, validate and
  are accepted by the driver as pipelines; shaders of our own run correctly on the GPU. None of the
  title's shaders has drawn anything yet.

## D8. Descriptors: mirror the console heap into a host descriptor buffer

- **Decided:** as `docs/architecture.md` section 6.4. First version compares heap records before each
  submission and rewrites changed host descriptors.
- **Why:** the translator's shaders index by console heap position; the heap is pool memory, so no
  faults are needed to see changes.
- **Turned down for now:** reading the record in the shader (needs a translator change).
- **Wrong if:** in replay it costs more than VIctory's own figure for the same work (35 to 46 ms over all
  threads at 5,850 draws), or it lands on the pacing path. The aim is well under that; no number is
  promised before it is measured.
- **Note, 2026-11-28 (later):** the host side is eight sets over one descriptor-buffer region with
  mutable types, 64 bytes a slot (`crates/tessera-shaders/src/layout.rs`). Under VIctory the heap holds
  VIctory's own 12-byte tokens, so "compare the console heap" means comparing whatever encoding our shim
  writes; the shim is free to choose one that makes the compare and the rewrite cheap.
- **Note, 2026-11-28 (evening):** in the replay of a synthetic frame (1,000 view records, 200 changing a
  frame) the compare and rewrite took 0.013 ms. A real frame mirrors about 23,000 records, so scale that
  by a hundred before believing it, and the making of real views (textures) is not in it. Heap pages
  must be class S: in class V the same compare took 9.2 ms.

## D9. Rust, with `ash`

- **Decided:** as `docs/architecture.md` section 8. Crates: `ash` 0.38, `libc`, `tracing`, `thiserror`,
  `anyhow`, `divan`; a hand-written `repr(C)` ring in `tessera-proto`.
- **Why:** the vendored parts are Rust; both sides share layouts as one crate; `ash` exposes every
  extension unwrapped.
- **Turned down:** C++ (no shared crates with the vendored code); a safe Vulkan wrapper or wgpu (they
  hide the extensions the design depends on; the wgpu point is a judgement, not a measurement).

## D10. Measure on recorded frames before building the game path

- **Decided:** the order in `docs/roadmap.md`: pool, trace, replay renderer, and only then the shim.
- **Why:** live runs here drifted by 80 ms between two sessions of the same build. A recorded frame
  gives the same input every time, with no game running and no builds during play.
- **Wrong if:** recording a console-level frame from VIctory proves harder than writing the shim itself.

## D11. Vendoring

- **Decided:** copy the needed VIctory crates into `vendor/` from the run 25 tree, each with a note of
  the commit and of our local changes. Milestones 1 to 3 need only `victory-shader` and
  `victory-formats` in the workspace. The trace recorder (milestone 2) is a patch applied to a full copy
  of VIctory kept outside the workspace, since its hook sites are in VIctory's GPU crate. The loader and console-API crates come in at milestone 4, with VIctory's GPU crate
  replaced by `tessera-shim` exporting the symbols the console-API crate uses (about 25).
- **Why:** the console-API crate depends on the GPU crate directly, and Cargo cannot remove a
  dependency of a dependency, so a plain git dependency does not work.
- **Wrong if:** upstream splits that dependency; then depend on upstream instead.

## D12. Nothing from a game or the console SDK in the tree

- **Decided:** `docs/policy.md`.

## D13. The GPU sees title addresses through a sparse buffer

- **Decided:** one sparse Vulkan buffer mirrors the title's graphics address range; every page mapping
  the title makes is also a sparse bind of the same pool page. Bursts of binds are batched off the
  pacing path.
- **Why:** measured in `experiments/sparse-mirror`: exported pool memory binds at 64 KiB granularity,
  16,385 shuffled binds with an alias read back right by copy and by compute shader, per-submission cost
  unchanged, one rebind about 7 us.
- **Turned down:** contiguous runs with a scratch copy for ranges that cross runs. Kept as the fallback;
  its GPU copy costs 0.4 to 1.4 ms per 4 MiB.
- **Wrong if:** draws through the sparse buffer misbehave or are much slower (bulk copies out of class V
  were 3 times slower through sparse), or the calls turn out invalid once a validation layer is
  installed and a later driver enforces it.
- **Note, 2026-11-28 (later):** draws through the mirror are measured and right. Binds cost 45 to 50 us a
  page with the residency flag the title's address range needs, and hold the queue: 180 to 200 ms for
  4,096. Ordinary frames are fine; bursts are not, until binds run on a queue of their own (untried).
  If that cannot be done, the fallback (runs plus scratch copies) comes back for burst-heavy scenes.
- **Note, 2026-11-28 (evening):** binds are now lazy (on first GPU use), never undone, issued on the
  sparse-only queue and paced when streamed in the background (`experiments/sparse-queue`). A burst of
  4,736 mapping changes costs about 18 ms instead of 238 ms. Frames whose draws read hundreds of
  never-bound scattered pages use the scratch-copy fallback, which is therefore part of the design and
  not only a reserve. A second queue by itself did not keep draws fast; pacing did.

## D14. All memory from the console's memory calls is pool memory

- **Decided:** every allocation the title gets through the console's memory calls is backed by the pool
  (class S unless known write-only), not only what it marks as graphics memory; so is what the shim
  allocates on the title's behalf.
- **Why:** on the console all of it is one kind of memory and the GPU may read any of it. In VIctory's
  census part of the title's GPU-read buffers sat in ordinary committed memory.
- **Turned down:** pool only for flagged graphics memory, with copies for the rest. That is the old
  design again for whatever falls outside.
- **Wrong if:** pinning that much driver memory hurts the system (10 GiB took MemAvailable from 17 to
  7.7 GiB in the scale test), or the title reads GPU-heavy data from memory Wine gave it directly.

## D15. The standard output size is the title's 1080p mode (2026-11-30)

- **Decided:** runs use `VICTORY_OUTPUT=1920x1080` (the vendored loader patch,
  `vendor/victory-loader/src/resolution.rs`); the title then renders at about 1280x720 (its own 2/3 scale).
  The launcher sets it by default; `VICTORY_OUTPUT=` (empty) or another mode overrides it.
- **Why:** the M3 gate. At the default size the spot's live GPU time is 44-46 ms; at 1080p output it is
  32.1-32.2 ms at matched draws (live36 against live35). The user counts 720p at 30 fps as a win.
- **Turned down:** stopping at the gate, and lowering the target below 30 fps.
- **Wrong if:** the GPU time at this size rises past 33 ms once the world is lit, or the 1080p mode breaks the
  picture in a way the default size does not (the user saw flashing every frame in live36; cause unknown).


## D16. The memory model (R4), PROPOSED, open for the user (2026-11-30)

- **Status:** proposed. Not decided. The user decides at Gate 2 (`docs/SYSTEMATIC-PLAN.md`, section 5). Evidence and
  every label: [research/59](research/59-memory-model-options.md).
- **Options:** (A) copy and compare, today; (B) copy, with writes known at the source; (C) shared pages through
  VIctory-xmem's patched RADV; (D) shared pages through standard Vulkan external memory, VKtory's umem in full; (E)
  tessera's pool, research/31-34 and 48; (H1) E with umem's bind ordering and completion rules, the HLE untouched;
  (H2) H1 plus umem's HLE model, which edits `xmem.rs`.
- **Recommended (not decided; a recommendation):** H1. Keep the pool and the offset mirror with lazy binds; add binds ordered after
  in-flight GPU work on timelines, with frees deferred until both timelines pass, on a sender thread; release the title
  at the fence (W5a), then at Execute (F2); apply page-mapping changes in queue order. Keep A's copy path for
  Wine-backed ranges and as the same-window control.
- **Why recommended:** E is the only option that has run with the title's physical-page memory on shared pages on this
  card (pool3: 15.45 GB of views on pool pages, 194 MB on Wine; livepool1), with the vendored HLE unchanged. Its private
  commits stay on the copy path (research/59 section 5). Its open defects are orderings
  that umem has built and that need no HLE edit. Capture replay, the one stock feature only umem's address form needs,
  is not needed with a single mirror buffer. Measured baseline the choice is judged against: live36, wall 196-198 ms,
  copy stage 90-91 ms (`desc_buffer` 46.5, `root_srv` 33-35, `desc_heap` 3.6-4.1), descriptors 37-38, record 26,
  fence 23-24, GPU 32 (one run, research/57).
- **Would be turned down if adopted:** C (a pinned driver fork, and the user's rule that forks are read, not run); D in
  full and H2 for now (both break the byte-identical HLE; the `xmem.rs` exception of research/15 is "not yet decided by
  the user"); B as the model (write-watch is refused for the three large sites, live16).
- **Questions for the user besides the option:** whether `xmem.rs` may be edited (decides whether D or H2 are open at
  all); whether the in-flight rebind test may run on the card (GPU, no game).
- **Wrong if (the recommendation):** a livepool run with W5a still draws the world black, or its copy stage stays above
  30 ms with the world on pool pages; or, with H1 built, the wall at matched draws does not fall by about the copy stage
  removed, less any rise in fence time; or the bridge or remap path shows up on the presenting thread's critical path
  (then H2 is the cheaper route and the HLE rule goes to the user).
- **Notes this would need if adopted:** H1 a note under D13 (bind ordering, sender thread) and D14 (private commits
  not on the pool). H2 also under D3, D5 and D11. D in full under D3, D5, D11, D13 and D14. C under D4, D5 and D13.
