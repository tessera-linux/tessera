# 58. VKtory: what bears on tessera (2026-11-30)

VKtory (`../VKtory`, github vktory6/VKtory, GPL-3.0, 12 squashed commits of 2026-11-30) is a VIctory fork for Linux
with a direct Vulkan backend in a Wine unixlib (`greenfield/vkback`) and title memory that is GPU memory
(`greenfield/umem`). Its stated target is an RX 9070 XT (RDNA4) on RADV only. Four read-only scouts read it
(memory, renderer CPU path, shaders and GPU, safety and claims). Nothing was built or run. The full reports are
outside the tree in `<work>/vktory-scouts/` (`umem.md`, `vkback-cpu.md`, `shaders-gpu.md`,
`safety-claims.md`).

Labels: **code** = a scout read file:line in VKtory; **checked** = Claude opened that line too; **sourced** = VKtory's
own doc, their numbers are from their 9070 XT and are not measured here; **measured** = on this machine, command
named; **guess**.

**Standing:** VKtory is reading material like every fork (`research/54` standing note). An idea from it enters
tessera after our own measurement supports it.

## Summary

VKtory is the closest fork to tessera so far. Same lineage of descriptor tokens (`[tag, index, generation]`, tag
`vVIE`, `greenfield/frame/src/views.rs:1-10`, checked), same heap size (1,245,184 slots, code), same idea of title
memory backed by GPU memory and a sparse mirror. The difference: **VKtory runs that memory model live, on stock
Proton and stock RADV** (code: no patch files, no ICD or library overrides; README asks for "Proton (Experimental
or 10+)"). VIctory-xmem needed a patched Mesa and wineserver for the same goal (`research/39`).

## This machine against VKtory's requirements (measured, `vulkaninfo`, 2026-11-30)

AMD Radeon RX 6800 (RADV NAVI21), Mesa 26.2.5, Vulkan 1.4.354. Every extension umem and vkback enable is in the
card's list (264 extensions dumped), including `VK_EXT_descriptor_buffer`, `VK_EXT_robustness2`,
`VK_EXT_mesh_shader` (required at `greenfield/vkback/src/dev.rs:89`, checked), external memory fd and dma-buf.
Features true: `sparseBinding`, `sparseResidencyBuffer`, `nullDescriptor`, `descriptorBuffer`,
`descriptorBufferCaptureReplay`, `bufferDeviceAddressCaptureReplay` (core struct; the legacy EXT struct reports
false), `subgroupSizeControl` (min 32, max 64), `computeFullSubgroups`, `meshShader`, `geometryShader`,
`rayQuery`, `rayTracingPipeline`.

**Not tested:** whether RADV places a sparse buffer at a requested capture-replay address on this card. umem's
title window depends on it. One small probe answers it (needs the GPU, the user's go).

## Memory: umem (priority)

1. **Title memory is dma-buf memory mapped at the title's addresses.** Each piece of title GPU memory is a Vulkan
   allocation exported as dma-buf and mapped `MAP_SHARED | MAP_FIXED` at the title's address
   (`greenfield/umem/src/lib.rs:438-444`, checked; allocation `:734-767`, code). One `.so` holds umem and vkback
   and one Vulkan device.
2. **The GPU sees title memory through a sparse window at title address + bias.** A 128 GiB sparse buffer is made
   with `DEVICE_ADDRESS_CAPTURE_REPLAY` and a requested opaque address; the bias is computed and must agree across
   windows (`lib.rs:925-946`, checked). RADV cannot give device address = title address (sourced).
   Shaders read it through 64 flat 2 GiB views instead of tessera's t254 directory
   (`greenfield/vkback/src/flatviews.rs`, `crates/victory-shader/src/emit/memory_flat.rs`, code). Unbound pages
   read 0, "not proven against the console" (sourced).
3. **Binds ordered on two timelines.** Each bind flush waits for the previous flush and for the renderer's last
   submitted value; every submission waits for the binds; freed chunks wait for both
   (`greenfield/umem/src/binds.rs:319-336, 420-458, 518-547`, code). Binds go out on their own thread, adjacent
   binds merge, a re-bind of the same range replaces the pending one (`binds.rs:85, 269, 365-395`, code).
   **Answers `research/31` defect 9** (rebind not ordered after in-flight use).
4. **GPU-only spaces get no CPU mapping.** A page-mapping copy into a GPU-only space becomes a sparse bind only
   (`crates/victory-hle/src/modules/xmem.rs:2241-2252, 2331-2334`, `greenfield/umem/src/mapping.rs:410`, code).
   Sourced: every copy destination in their boat scene was in this space; host `mmap` calls fell 650k to 296k.
   Bears on `research/30` (CopyPageMappingsBatchX at 60-85 ms a call here).
5. **Physical pages are pool pages, not Wine section pages.** CPU views are a private commit, then the dma-buf
   `mmap`, then `VirtualProtect`; DirectStorage and other HLE writers write through a second mapping of the same
   pages (`xmem.rs:631-634, 673-695, 2241-2292`, code). **Answers `research/34` sections 1 and 4** (DirectStorage
   page lists bypass the overlay; double counting). Costs an HLE edit, which tessera's byte-identical vendored HLE
   rule forbids today.
6. **dma-buf pages refuse `process_vm_readv`** (a code comment, not a measurement:
   `greenfield/vkback/src/selfread.rs:146-157`; workarounds: `write()` into a pipe, or a temporary `mmap` of the
   chunk's fd, `mapping.rs:347-373`). **Bears on `research/34` section 2.3** and agrees with pool1's 10,710 of
   10,710 mismatches.
7. **Buffer and root views are plain device addresses** (`greenfield/vkback/src/bufview.rs:77-140`,
   `greenfield/vkback/src/lib.rs:2601-2620`, code). Under this model tessera's `root_srv` and `desc_buffer`
   copy-stage sites would have nothing to copy (guess for tessera). In live36 (one run, `research/57`) they are
   33-35 ms and 46.5 ms of a 90-91 ms copy stage; `desc_heap` is 3.6-4.1 ms there (it was 169 ms in run 8,
   `research/38`; which change brought it down is not isolated). VKtory does not remove the heap part either: it
   still syncs the descriptor heap by write-watch, about 11 ms a frame and about 11k slots re-resolved a present
   (sourced). *Corrected 2026-11-30: the first version of this note quoted run 8's figures as current.*
8. **Placement:** 64 MiB chunks (sourced in a code comment: RADV lists every buffer object on every submit; 4 MiB
   chunks cost 2.4 ms a submit, 64 MiB 0.37 ms); console attribute decides VRAM or GTT-cached with a 3.5 GiB VRAM
   cap (`lib.rs:53-60`, code); the CPU never reads VRAM (`lib.rs:1152-1158`, code).
9. **Applied in queue order:** CopyPageMappingsBatchX is applied only after earlier submissions are on the GPU
   (`greenfield/vkback/src/maporder.rs:1-27`, code). Bears on `research/48`.

**umem's weaknesses (code):** binds are eager (sourced: `vkQueueBindSparse` 26-31 s per 45 s of stream-in; tessera
binds lazily); the sparse window lacks the external-memory declaration tessera already fixed (`lib.rs:928-937`);
partial frees inside a chunk are reused before the GPU is done (`lib.rs:893-904`); the pool-window alias gets
binds nothing uses, 9 % of all binds (`docs/learnings/known-wrong.md:102-104`, sourced); allocations under 64 KiB stay ordinary
memory. Several docs disagree with the code (`memory-placement.md` names `VK_EXT_map_memory_placed`, which no code
uses; window size, chunk size and VRAM cap differ). Code wins.

## Renderer CPU path: vkback

- **Descriptors are `VK_EXT_descriptor_buffer` bytes** in two global buffers, bindless arrays per type indexed by
  the title's slot number, written straight into mapped BAR memory (`greenfield/vkback/src/descjob.rs:133-159`,
  `lib.rs:146-155`, code). A helper thread makes the bytes (`descjob.rs`); sourced: renderer -6 ms, helper about
  11 ms, the list thread +2.5 ms.
- **How writes are learned:** per draw, the PE side reads only the table entries that draw's shaders use and sends
  20-byte slot reads (`crates/victory-gpu/src/draw.rs:230`, repeats dropped at `record.rs:590`, code); each
  Execute syncs the heap by write-watch (`crates/victory-gpu/src/descriptor/sync.rs:51`, code); sourced 27-32 ms a
  frame on the title's submitting thread. Unix side: a slot cache keyed on the three token words
  (`greenfield/vkback/src/slotcache.rs`, code; sourced 65-85 % hits). This is `research/44` option 4.
- **Threads:** decode, renderer, descriptor helper, three tape-replay recorders (`tape.rs:305, 472`), a submit
  thread that merges submits (`submit.rs:229`), a fence thread on one timeline semaphore (`lib.rs:694`). The
  renderer never waits for the GPU (code). Their own data: renderer-only cuts did not move fps three times
  (sourced), which is the serial chain of `research/57`.
- **RADV detail (sourced, `title-waits.md`):** waiting on a not-yet-signalled timeline moves RADV's queue to its
  submit thread for good.
- **An out-of-range descriptor index hangs RADV silently** (ring timeout after about 2 s, no fault; sourced,
  `vkback-descriptors-and-hangs.md`). Fixed by sizing every binding to the translator's clamp. Whether this bears
  on tessera's live14 GPU fault is a guess, untested.
- **Research 57 (parked):** idea 1 (build each host descriptor once per stable view) was built as `slotmemo.rs`,
  saved about 0.8 ms and was removed (sourced); idea 2 (hook the title's descriptor writers) exists as
  `port_descriptors.rs`, off by default, tied to one title build, no result in their docs; Close-time preparation
  is their next step, not built. Recorded here only; 57 stays parked.

## Shaders and GPU

- **Rectangle lists (topology 17)** are drawn with a geometry stage from `rect_list_gs`
  (`greenfield/vkback/src/lib.rs:2383-2385`, code). tessera's vendored `emit/rect.rs` already has
  `rect_list_gs` (one line differs), so `research/40`'s dropped draws could use it plus dxil-spirv. Topologies 18
  and 19 are not handled there either. Their corner rule differs from plan W2a's; which one the console uses is
  unmeasured.
- **ExecuteIndirect clamps run in an epoch prologue,** so indirect ops no longer end the render pass
  (`greenfield/vkback/src/sync.rs:1-3, 51-52`, checked). Sourced: GPU per present 62 to 34 ms, attachment
  barriers 2.07M to 9.3k a run. tessera's `research/18` shows the same symptom (3,478 of 4,623 barriers are clamp
  barriers); tessera's `barrier_all` still ends rendering (`crates/tessera-render/src/lists.rs:689`, code).
- **Translator fixes tessera's vendored copy lacks** (code): wave-wide scalar and lane branches
  (`emit/lower.rs:572-740`), LDS flags, init and bounds (`lds_flags.rs`, `lds_init.rs`, `lower.rs:5455`),
  DispatchX thread counts (`dispatch_threads.rs`; tessera has `USER_DISPATCH_THREADS_X`, not compared),
  `ds_bpermute` per 32-lane half (`lower.rs:5533-5570`). Sourced: the bpermute fix feeds the shadow-mask
  generators; ray-tracing structure views had no address, so walkers read address 0.
- **Host facts before translating:** VKtory calls `set_vkback_host` (wave 64, RDNA, raw views;
  `lower.rs:1404`, code). tessera calls no `set_host_*` function (measured: `grep -rn set_host_ crates` = 0).
- **Console wave size per stage:** compute gets the declared WaveSize else 64, mesh and task 64
  (`greenfield/vkback/src/pipejob.rs:76-149`, code). Sourced: dxil-spirv's own choice broke a counting sort.
- **Robustness2 as baseline** (`umem/src/lib.rs:552`, code). tessera sets `robust_buffer_access = false`
  (`crates/tessera-render/src/device.rs:282`, checked). Sourced cost: +75 % on coherent-wave loads.
- **Other:** GPU detile via a run-copy compute shader (`detile_rows.comp`, GFX10.3 layouts, which match this
  card's family); redundant per-draw `vkCmdSet*` skipped (sourced -2 ms a present); depth and stencil colour
  twins by buffer copy (`twin.rs`).
- **Do not carry over:** findings tagged GFX12 (cache-scope patch in `coherent.rs`, DCC with mutable formats, L2
  coherence) do not hold on this card. Nothing in VKtory matches the white area of `research/26` or the exposure
  strobe.

## Safety and claims

- **Safety (code, static read):** the only network step is a `git clone` of dxil-spirv pinned to a commit
  (`tools/build-dxil-probe.sh:16-20`, checked); the pre-commit hook runs `cargo xtask policy --staged` only
  (checked); no `curl`, `wget` or `sudo` in scripts (measured, grep); all crates from crates.io; the title's network
  is limited to loopback (`crates/victory-hle/src/modules/net.rs`); 531 tracked files, no binaries or game data.
- **Claims:** the README's 23.1 fps boat number is one run (their roadmap gives 20.9-25.7 fps for other runs that
  day); prison 22-23 fps is three interleaved runs but predates later merges; "no crash in a 45-minute session" is
  prose for one build, with no log in the repo; the 62-68 ms D3D12 comparison is from another day. 113
  `// shortcut:` markers (measured, grep), 44 in `emit/lower.rs`. Picture correctness rests on reference shots not
  in the repo.

## What tessera has that VKtory lacks

Lazy sparse binds with RDNA2 numbers; the external-memory declaration on the sparse buffer; RDNA2 measurements;
the recorder, offline replay and live tee; per-present cost lines and the wait ledger; the ruled-out list.

## What this changes

Nothing is decided here. The memory findings are input to R4 (`docs/SYSTEMATIC-PLAN.md`), drafted as
`research/59`. The first experiment any umem-like option needs on this card is the capture-replay sparse window
probe above.
