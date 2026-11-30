# 07. First real trace (2026-11-28)

Status: partly done. Written when the session ran out of budget. Every number says the command that gave it;
numbers without one were not measured. Game data stays under `<work>/tessera-data/`
(`TESSERA_DATA_DIR`); nothing from the traces is in the tree.

## Traces

- Trace 1: `.../tessera-traces/20261128-163334/trace-1795872895.tess`, 3.3 GB, 12 executes, no present, cut inside a Pages chunk
  (epoch 13, 40 header bytes written, payload never). Used for: step 1 stats, step 2 shaders.
- Trace 2: `.../20261128-170827/trace-1795874988.tess`, 3.6 GB, 25 executes, 1 present. The present falls after execute 23: frame 1
  is executes 1 to 23 (224 recordings, 49,567 list records, 782 draws, 1,804 dispatches, 6,472 indirect draws); frame 2 holds 2 executes.
  Treat frame 1 as the frame to measure. Used for: stats, check, the replay attempts. The 19,104 shader hashes are identical in both
  (`tessera-trace dump <file> | grep stage | sort | md5sum` gives the same sum for both).

## Step 1: reader (done)

- `tessera-trace check` separates "cut short" (file ends inside a chunk, no Index) from damage. Trace 1: 11 damage lines, all
  allocators named by `CreateList` and never created (13 ids, 620 uses): a recorder defect. Trace 2: `ok as a cut-short prefix`, no damage.
- `stats` (command: `tessera-trace stats <file>`, 2.4 to 3.8 s) now also prints, from real data: list opcode histogram, pipeline kinds, resource kinds
  by dimension and how they got memory, textures by format, view kinds and dimensions, layout tests, ExecuteIndirect uses, the page table
  at the end of the file, objects named and never created. `dump` and the replayer read a cut file as a prefix.
- Trace 1 numbers: pipelines 84,244 = 2,742 compute (CS) + 3,031 stream MS + 22,448 MS+PS + 45 VS + 55,978 VS+PS; 19,104 distinct
  shader hashes; 1,506 distinct whole states. Stream subobjects present in every one of 81,502 stream pipelines: BLEND (332 bytes),
  SAMPLE_MASK 4, RASTERIZER 44, INPUT_LAYOUT (variable), TOPOLOGY 4, RENDER_TARGETS 36, DEPTH_FORMAT 4, SAMPLE_DESC 12,
  DEPTH_STENCIL1 60. No unparsed tail. Resources: 49,873; buffers 3,975 (1.0 GiB, 3,963 at a title address), textures 45,898
  (22.4 GiB of title memory described; BC1, BC7, BC7 sRGB dominate); layouts 0x105 x32,949, 0x100 x6,529, 0x10a x5,347, 0x102 x378,
  0 x695. Views: 6,025 shader, 1,981 unordered, 30 console samplers, 1 constant; 97,258 placed-view shapes, 93,181 of them buffers.
  Descriptor heap of 1,245,184 slots (the layout's heap array holds 1,048,576). Command signatures: strides 16 [draw], 20 [indexed draw],
  12 [dispatch], 12 [dispatch mesh], 12 [argument type 105, unknown to us].
- Trace 2: page table at the end: 267,827 slots mapped (16.4 GiB), 241,966 physical and 25,861 private; 139,307 distinct ids; 71,136
  ids shown at more than one address (at most 9); 9,374 contiguous runs, largest 153,827 pages (9.4 GiB); span 0x10000 to 0x10e2530000
  (67.5 GiB). Snapshot has data for 55,249 ids (3.0 GiB); 84,058 shown ids have no entry. The header flag "snapshot complete" is 0, so
  an absent page is "not captured", not "zero". 139,957 ids are allocated: a pool holding all would be 8.5 GiB, so the replay gives a
  pool page only to ids with data or written by the GPU (see below).

## True layouts (read in VIctory `descriptor.rs`, `descriptor/host.rs`, `sampler.rs`; tested on trace 1)

- View description words are the host's `D3D12_*_VIEW_DESC` in memory, union at 8-byte alignment. SRV: 0 format, 1 dimension, 2 component
  mapping (0x1688 in 6,015 of 6,015), 3 padding (zero in 6,006; the other 9 have no resource), buffer: 4-5 first element, 6 count, 7 stride, 8 flags
  bit 0 raw; 2D: 4 mip, 5 mip levels; 2D array: 6 first slice, 7 size. UAV: union at word 2; buffer: 2-3 first, 4 count, 5 stride, 6-7 counter, 8 flags.
  Test (`tessera-trace stats`): buffer SRV ranges inside the resource with the true layout 3,064 of 3,064; the earlier assumption
  (first at words 3-4, count 5) gave 9 that do not fit and tests nothing else. Fixed in `descriptors.rs`; scenes use the true words.
- Placed view: `DefineShape.rest` are view words 0-9 (then 12-15); the address stands for words 10-11; first element counts from it.
  `resource_desc` is the 14-word `D3D12_RESOURCE_DESC` (word 7 = array size low 16, mips high 16).
- Pipeline stream: every subobject is the recorded bytes after the 4-byte type word, so lengths are VIctory's size minus 4 (BLEND 332 = 328 + 4
  alignment, per target 40 bytes). All layouts match `D3D12_*_DESC` (RASTERIZER 44, DEPTH_STENCIL1 60 with the bounds flag at 52,
  RENDER_TARGETS count + 8 formats, SAMPLE_DESC count and quality). Console type numbers: amplification 23, mesh 24.
- RTV words: format, dimension (4 = 2D, 5 = 2D array), mip, first slice; DSV: format, dimension (3 = 2D), flags, mip, first slice, size.
- Sampler: console sampler 27 words as in `sampler.rs` (mag w1, min w2, mip w3, mode w5, address w6-8, LODs w9-10, bias w11, aniso w13, compare w16, border w17-20).

## Step 2: shaders (done on trace 1)

Commands: `tessera-replay shaders <trace> --threads N --runs R [--validate] [--write-cache]` (built with `DXIL_SPIRV_DIR=.../dxil-spirv-new/build`,
feature `dxil-spirv`).
- 19,104 containers (VS 1,163, PS 8,522, MS 6,685, CS 2,734; no GS/HS/DS/AS). Translator failures: 0. dxil-spirv: 19,080 converted, 24 compute
  shaders fail with "Compute reads push constant member N, outside its 24 user data words" (a limit of our layout: compute reads more than
  24 user-data words; compute does not use the pixel group's 24 words, so allowing 48 for compute is the likely fix; not done, not tested).
  `spirv-val --target-env vulkan1.3 --scalar-block-layout`: 19,080 modules, 0 failed.
- Time, 8 threads, run 1: 140.2 s wall; per shader (translate + convert) mean 56.6 ms, p95 126.7 ms, max 28.0 s (cpu 1,050 s; the translator
  915 s, dxil-spirv 166 s). Single thread, run 1 (`taskset -c 11`): 651 s wall, cpu 618 s (translator 538 s, dxil-spirv 113 s), mean 34.1 ms, p95 88.8 ms,
  max 4.5 s. Runs 2 and 3 of the single-thread job were still running when the session ended (`tessera-data/shaders-single.txt`); the pool job was run once
  (the first, uncached run, which also wrote the shader cache, 2.2 GB, under `tessera-data/shaders`). One run is one sample; the 28 s versus 4.5 s maxima differ
  between runs and show a very slow outlier shader or contention, not measured which.
- Pipelines on the GPU (`tessera-replay pipelines`, written and compiled, mesh pipeline creation implemented): NOT RUN. Next action: build and run
  `tessera-replay pipelines <trace2> --count 2000 --threads 8`, read the rate, then `--count 0`.

## Steps 3 to 5: pool and replay (code written, first run lost the device)

Implemented (all in `crates/tessera-render`): lazy pool pages (`world.rs`: ids without data get no pool page, they read as zero on the GPU, pages get
a pool page when snapshot data arrives, in title address order so sparse binds merge, or when a descriptor, root view, copy or write names them for writing);
recommended lazy mirror options; exact-address reservation attempt; lazy pipelines (built when a submission names them), mesh pipelines, depth bounds, sample
count, interface check (`iface.rs`); lazy images with a block sub-allocator (`objects.rs`), all-mip texture conversion and batched upload with per-format counters
(`textures.rs`); descriptor mirror with the true layouts, typed buffers, samplers, placed views (`descriptors.rs`); `DispatchMesh`, `ExecuteIndirect` (draw,
indexed draw, dispatch, mesh signatures, count buffers), `CopyTextureRegion`, memory writes, depth bounds, per-opcode executed counts and reasons
(`lists.rs`); GPU timing as elapsed from the first title draw to the end of the last recording with draws, per submission (`submit.rs`); `--dump-targets`;
`--pool-gib`, `--pool-v-gib`; debugging aids `TESSERA_SPLIT=1` (one submission per recording) and `TESSERA_MAX_DRAWS=n`.
The "heaps and CPU-read ranges in S, the rest in V" split for `--class v` is written (`World::set_cpu_read_ranges`) and untested.

Result: on trace 1 and on trace 2 the replay builds the pool and plays the memory and object records, then the GPU device is lost at the first submission.
With `TESSERA_SPLIT=1` on trace 2 the loss is in recording 0 of the first execute (trace recording 453, a compute list: `SetPipelineState`, a descriptor table,
one `Dispatch`); the driver's report says `PERMISSION_FAULTS: 3`, a GPU page fault. Cause not found (unmeasured). Candidates, none tested: a buffer descriptor or
root view naming pages that are not bound (lazy binds are queued by `ensure_range` and flushed before submit; check the flush order), a write to a data-less
page, a heap slot index past the layout's 1,048,576, the 24 compute shaders' limit. Next action: run `TESSERA_SPLIT=1 TESSERA_MAX_DRAWS=1` on trace 2, then
bisect; look at the faulting address in the driver output against `World` shown/real ranges.
No timings of the replay (CPU per call, GPU ms, cold pages, bytes from class S, class V) were obtained. No target images were written.

Memory and time before the first submission were not recorded in this document; `replay-try1.txt` in tessera-data has nothing past the failure.

## Tests

Feature off: `cargo test --workspace` passes. Feature on (`DXIL_SPIRV_DIR=... cargo test -p tessera-render --features dxil-spirv`): 5 of 7 scene tests pass;
`aliased` and `class V aliased` fail at frame 3 (96 pixels differ): the remap of one address after lazy binds. Cause not found. The scene tests
now use the true view words (scenes.rs `raw_view`, `raw_uav`) and assert the replay waited for the GPU instead of non-zero title-draw time.
`cargo clippy` for our crates still has warnings (a duplicated branch in `descriptors.rs`, complex types); not cleaned.

## Format gaps and recorder defects (consumer's side)

- Trace 1: allocators named by `CreateList` that were never created (fixed in trace 2).
- Cut files end after a Pages chunk header with no payload: the writer writes the header first; a reader cannot tell whether more was meant.
- `header.flags` finished/snapshot-complete are 0; the snapshot is a subset, so absent pages are unknown, not zero.
- Command signature argument type 105 (stride 12) has no meaning in the format document.
- The view heap (1,245,184 slots) is larger than the layout's heap array (1,048,576): slots above are skipped and counted.
- BLEND is documented as 328 bytes after the type word; it is 332 recorded.

## What this means for M3

Gate questions 1 to 3 are not answered: no frame was replayed on the GPU. What the data does bear on: the snapshot holds 3.0 GiB of 8.5 GiB of allocated pages, so
class S pool memory for a frame is about 3.2 GiB, not the allocated size; the title maps 267,827 slots with at most 9 aliases per page and runs up to 9.4 GiB,
which is the case the sparse mirror was built for; 84,244 pipelines collapse to 1,506 distinct states and 19,104 shaders, so pipeline creation per frame is a
cache question, not a per-draw cost; the shader conversion costs 34 ms mean per shader on one thread (about 11 minutes for all 19,104), so shaders must be
converted ahead and cached. Nothing here says anything about 30 frames a second.
