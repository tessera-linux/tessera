# 13. Samplers, non-record view slots, and writes to unmapped pages (run 3 trace)

Written 2026-11-28. Trace: `<work>/tessera-traces/20261128-172833/trace-1795876185.tess`.
Labels: **measured** (command named), **read-in-code** (file:line), **guess**. Outputs of the commands are in
`<work>/tessera-data/res13-{heaps,tables,writes}.txt`; raw heap dumps (game data, outside the tree) in
`.../tessera-data/heapdump/`. New tool code (CPU only): `crates/tessera-trace/src/heaps.rs`, subcommands
`tessera-trace heaps <file> [--dump DIR]`, `tables <file>`, `writes <file>`. Built into
`.../tessera-data/target-trace` (`nice -n 19 cargo build --release -j 2 -p tessera-trace`). No GPU, no game, no recorder build.

## Summary

1. **The trace does hold the sampler heap. The "0 of 128 non-zero" result is a consumer bug, not a recorder defect.** The
   shader-visible sampler heap has 54 slots with `vVIE` records, and all 54 resolve to the 30 console-sampler definitions.
2. The 425,945 non-record slots (at the end of frame 1) are **not console descriptors**. They are (a) 211,835 free-list slots of the
   title's own descriptor allocator and (b) 214,110 slots of ordinary buffer data that share the heap's memory. There is no raw
   RDNA descriptor to decode. Only 1,705 of the 61,463 slots that frame 1's bounded tables cover are such data.
3. The 264 (88 per frame) bottom-of-pipe writes go to title memory the recorder never followed: sync counters between lists
   (the same addresses are waited on by `Wait64BitValueX`). Nothing in the trace maps those pages, by design of the scope.
4. **Run 3 is good enough to judge a picture of frame 1 as far as samplers, heap slots and these writes go. A fourth capture is not needed for them.**
   No recorder change was made or is needed.

## 1. Samplers

### 1.1 What the title does (measured)

- Heaps (`tessera-trace heaps`): heap 1 is the shader-visible sampler heap (kind 1, flags 1, 128 slots of 16 bytes, start
  `0xa3d5980`, one private page). Heap 2 is a non-shader-visible sampler heap (128 slots, start `0xa3d6540`, same 64 KiB page).
  Lists call `SetDescriptorHeaps` with both a view heap and the sampler heap (675 records in the trace; first ones
  `count: 2, heaps: [ObjectId(117440513), ObjectId(117440514)]`, `tessera-trace dump <file> --frame 1`).
- Content of heap 1 at capture start, at every present and at the end: 74 zero slots and **54 slots holding `vVIE` + index + generation 1**
  (`tessera-trace heaps`, output `res13-heaps.txt`). Slots 0-21 and 64-105 are used. Heap 2 (staging) holds the same 54 records plus
  74 non-zero slots that are free-list links (slot `i` holds `i+1`, the last holds `0xffffffff`): the title creates samplers in the
  staging heap with `CreateSamplerX` and copies them (plain 16-byte copies) into the visible heap.
- Check (python over `heapdump/heap-1-samplers-visible.bin` and the frame-0 dump): of the 54 records, **54 name a `DefineView` of
  kind 4 (console sampler) with matching generation; they cover all 30 kind-4 definitions** (`54 0 30`: ok, bad, distinct).
  The records do not change between presents (counts equal at present-1, -2, -3 and the end).
- Static samplers in root signatures: all 106 root signatures parse as DXBC containers with an `RTS0` chunk, version 2 (1.1).
  Static sampler counts per signature range 0..24. In frame 1, 8,154 of 9,386 draw-class records use a root signature that declares
  static samplers (`tessera-trace tables`). **No draw binds a root descriptor table that points into the sampler heap, and no root
  signature has a sampler-range table parameter** (table range types in all signatures: SRV 8,880, UAV 333, CBV 508, sampler 0; frames 1-3
  all `with a table handle inside the sampler heap: 0`).

### 1.2 How VIctory served them (read-in-code)

Two paths, neither is a "sampler table":

1. **Immediate samplers.** The four sampler words (the GPU's `SQ_IMG_SAMP_WORD0-3`) are decoded by the shader translator from the shader
   container and become static samplers `s<n>` in the host root signature
   (`victory-shader/src/emit/mod.rs:22-27`, `:343-345`, `:813-823`; `sampler.rs` `StaticSampler::from_words`;
   `victory-gpu/src/pipeline/host.rs:578-592`). The container's user-data layout names them as `RootType::ImmediateSampler`
   ("a sampler the root signature fixes", `victory-shader/src/native.rs:362`). The title's root-signature static samplers are
   therefore redundant with what the shader carries (guess: not compared on the trace; the render side already has
   `usage.immediate_samplers` and `CompiledShader.samplers`: `tessera-shaders/src/spirv.rs:31`, `compiled.rs:38`, `render/pipelines.rs:618`).
   Nothing from the trace is needed for these.
2. **Heap samplers.** A shader that indexes the sampler heap reads `SamplerDescriptorHeap[min(index, 2047)]`
   (`victory-shader/src/emit/shader.rs:500-540`); the index is computed by the shader from the heap address in its user data
   (`RootType::SamplerHeap`, `native.rs:370`). `CreateSampler`/`CreateSamplerX` write only the 12-byte record `[vVIE, a, b]` into the slot
   (`victory-gpu/src/descriptor.rs:1488-1502` `record`, `:1633-1644`) and mirror a host sampler from the console words
   (`descriptor/host.rs:4503-4506`, `sampler.rs` `console`).

### 1.3 What the recorder captured

- the heap object (`CreateDescriptorHeap`: kind, count, flags, slot_bytes, start),
- the heap bytes as ordinary memory (snapshot + epochs), which hold the records,
- `DefineView` kind 4 with the 27 console words (30 of them).
That is everything VIctory itself used. The recorder needs no change for samplers.

### 1.4 Why the dry run said 0 of 128 (measured count; mechanism read-in-code, not run)

`crates/tessera-render/src/dry_mem.rs:96-98,104-107`: a page id is kept only if the page's **start address** is inside a heap range
(`a >= s && a < e`). The sampler heap starts in the middle of its page (`0xa3d5980`; page start `0xa3d0000` is below `s`), so its page would not be
kept and its bytes would read as zero (this assumes the `Reserve` address of that page is 64 KiB aligned; not checked). Measured support: the dry run's own line says `608 page ids kept for descriptor heaps`
(`dry-final-20261128172833.txt`), and `tessera-trace heaps` shows the view heap alone maps 608 pages and the sampler heap one more
(609 would be right). The same defect hits every heap that does not start on a 64 KiB boundary; the view heap starts at `0xa650000` (aligned),
so it is not affected. Fix (not mine to make, `tessera-render`): compare the page's range `[a, a + 64 KiB)` with `[s, e)`, not its start address.
The real replay (`replay.rs`) may share the logic; whether it does is **not checked**.

### 1.5 The mapping rule for the render agent

For a sampler used through the heap (shader reads `SamplerDescriptorHeap[i]`):

1. Heap = the `CreateDescriptorHeap` with `kind == 1 && flags & 1` (one in this trace; ObjectId 117440514).
2. Read 12 bytes at `start + 16 * i` from the replay's memory **at the draw** (after `MemSync` of the draw's epoch).
3. `ViewRecord::decode`. Tag `vVIE` and kind bits 0 give `Entry{index, generation}`. Anything else: unset slot, bind the default sampler.
4. Take the `DefineView` with `index`; generation must equal; `kind == view_kind::CONSOLE_SAMPLER (4)`. Its payload is the 27 console words,
   decoded as in research/07 (mag w1, min w2, mip w3, mode w5, address w6-8, LODs w9-10, bias w11, aniso w13, compare w16, border w17-20;
   `vendor` `sampler.rs` `console`).
5. A sampler heap of `count` slots: the host array must have at least `count` slots (128 here); `min(index, 2047)` in the shader.

For immediate samplers (`RootType::ImmediateSampler`): words from the shader's own container, as the render side already does.

Unmeasured: how many of frame 1's pipelines use heap samplers rather than immediate ones (needs the shader cache usage bits: set 2
`SET_SAMPLER`, `tessera-shaders/src/layout.rs:270`, vs set 8). Not computed here.

## 2. The 405,652 "non-view" slots

### 2.1 Measurement

`tessera-trace heaps` (view heap 0, 1,245,184 slots of 32 bytes) at present-1 (end of frame 1; epochs 0 and 1 applied):

| class | slots |
|---|---|
| zero | 50,463 |
| `vVIE` entry / constant / placed | 205,802 / 136,901 / 426,073 (768,776) |
| not zero, not `vVIE` | **425,945** |

(At capture start the counts are identical to present-1; the dry run's 405,652 is the changed-slot count at its first syncs, the same population within 5 %.)
The 425,945 split (python over `heapdump/heap-0-views-visible.bin`; rule: word 0 `<=` slot count and words 3-7 zero means a link):

| kind | slots | rule |
|---|---|---|
| free-list link, only word 0 non-zero | 191,965 | w0 = index of the next free slot (or `0xffffffff`); words 1-7 zero |
| free-list link over a stale record | 19,733 + 137 | w0 as above; words 1-2 are the old record's address/shape words (a freed `placed` or `entry` record whose tag word the allocator overwrote); words 3-7 zero |
| buffer data | 214,110 | none of the above; 8 words of float-like or integer data |

Evidence for "free list": heap 2 (sampler staging) shows the same allocator; slot `i` holds `i+1`, terminator `0xffffffff` (section 1.1).
The free slots are one block, slots 139,264-327,679 (8,192-slot blocks of `free` only; `res13` python), plus single slots among live ones.
Evidence for "buffer data": all 214,110 lie at slot >= 163,840 (byte offset 5 MiB = `0xb150000`), and the trace has exactly one resource there:
`CreateResource` buffer, `address 0xb150000`, width/size 182,452,224, which covers the heap's tail (`tessera-trace dump --frame 0`, python
over `CreateResource.address`). Data and `vVIE` records are interleaved slot by slot above slot 360,448 (per 8,192-slot block about 6,000 records and
1,500-3,500 data slots). **Guess**: the title keeps GPU-read per-draw data (32-byte records, many with 3f800000 matrix diagonals) in the same
ring as its descriptors. No RDNA2 V#/T# layout is needed: **no slot holds a raw console descriptor** (no slot has a pattern of a resource descriptor that
the checks above did not already explain as a link or data). That is a negative result of one trace; a title that wrote raw descriptors would show up
as slots outside both classes, and there are none.

### 2.2 What frame 1's draws reference

`tessera-trace tables`: for each draw-class record the bound root signature (from the pipeline) gives each table parameter's range sizes; the handle set
by `SetGraphicsRootDescriptorTable`/`SetComputeRootDescriptorTable` gives the first slot. Frame 1: 9,386 draw-class records, 0 without a root signature,
0 unbounded view tables, 0 handles outside both heaps; **61,463 distinct view-heap slots are covered by bounded tables**. At the end of frame 1 they hold:

| class | slots |
|---|---|
| `vVIE` entry | 17,690 |
| `vVIE` constant | 7,629 |
| `vVIE` placed | 33,842 |
| zero (null view, unwritten) | 588 |
| free-list link | 9 |
| data (not a descriptor) | 1,705 (2.8 %) |

The 1,705 data slots lie inside table ranges whose declared size is larger than what the title filled (guess; not tested). Reads of heap
slots by computed index (the `t255` path, 4,030 of frame 1's draws, research/10 section 4.1) are not enumerable from the trace.

### 2.3 Decoding rules for the render agent

- `vVIE` tag: as research/07 and trace-format section 9.3.
- Word 0 != tag, words 3..7 zero, word 0 `<=` heap count or `0xffffffff`: **free slot, not a view**. Write a null descriptor (as for zero). Do not count it as a finding.
- Anything else at heap-slot index >= 163,840 (heap byte offset >= 5 MiB): **buffer data**. It is not a descriptor. Write a null descriptor for the slot,
  and **leave the memory as it is in the pool**: the buffer resource at `0xb150000` reads it. If the replay's heap mirror or `t255` code writes into or zeroes the
  title's heap memory, this data is damaged.
- Nothing else exists in this trace. If the dry run still reports "not a view record" after the fix of 1.4, count these three kinds separately instead of as one.

## 3. Write32/64BitValueBottomOfPipeX to unmapped pages

`tessera-trace writes` (`res13-writes.txt`): 264 writes in 147 recordings (168 `Write32`, 96 `Write64`; 88 per frame, equal to research/10),
**all 264** at execute time on unmapped pages, 46 distinct addresses in four 64 KiB slots:

| slot (address) | distinct addresses | role |
|---|---|---|
| `0x1005e0000` | 6 | writes of value 1244 in the Write32 form |
| `0x145970000` | 26 | Write64 of value 1244 (flush 2048) |
| `0x145980000` | 2 | same |
| `0x145990000` | 12 | same |

- No memory record of any kind (`Reserve`, `MapPages`, `MapScatter`, `UnmapPages`, `MapAlias`, `Release`) ever touched these four slots, and no mapped slot lies
  within 64 slots of them in the final page table (`tessera-trace writes`). So they were **never mapped in the trace; not mapped and unmapped later**.
- No `CreateResource` covers them (python over the frame-0 dump).
- The VIctory log (`poc/runrec-tessera-172833.log`) shows the title asked for title memory in these ranges through `xmem` before the capture:
  line 34 `last 0x141800000+0x49400000` (1172 MB, protection 0x22004, kind 0x203000), which contains `0x145970000-0x1459a0000`; line 65 `0x1005e0000+0x10000`
  (64 KiB). Lines 138 and others show `Reserve` records exist for the GPU-visible regions (9,033 in the trace); these two plain title-heap regions are not among them.
  Log line 241 and 11 later: `a list waits for a memory value address=0x1005e0000 ... met=true` (12 lines).
- `Wait64BitValueX` (87 in the trace) waits on addresses `5462556xxx` (= `0x14597xxxx`) with reference 1244, 1245, 1246 (comparison 7): the same
  pages. A list waits for the value an earlier list's bottom-of-pipe write stores. **These are inter-list synchronisation counters.**

Does it mean memory the recorder left out? Yes, as far as these 4 slots go: the scope is the memory objects, views and recorded spans refer to (`capture.rs`
`next_scope`), and a counter page nothing refers to is outside it. Is it a loss for the picture? Measured: research/10 section 3.1 finds 0 root views, 0 vertex or
index views, 0 indirect-argument ranges and 0 copies at unmapped addresses in frame 1. A shader that read these counters by computed address is not excluded (**unmeasured**).
Replay rule: execute the writes only if the page is mapped, else count and skip; treat `Wait64BitValueX` on an unmapped page as satisfied (the replay runs lists in order).
The first value, 1244, is also the reference of the first frame's waits, so order alone satisfies them.

## 4. Is run 3 enough?

- Samplers: yes, with the fix in 1.4 (a consumer change). The data is in the trace; no recorder change.
- Raw slots: yes. There is nothing to decode; handle the three kinds in 2.3.
- Unmapped writes: sync counters outside the scope; harmless for a picture of frame 1 by the checks above.
- Remaining limits that are not about these questions and stay as STATE.md says: frames 2 and 3 may show stale memory (TRACK=title), 6,577 MiB not followed after the start.
  Frame 1, right after the snapshot, is the trustworthy one.

**No fourth capture is needed for samplers, heap slots or the bottom-of-pipe writes.** What would change this: if, after the fixes, frame 1's picture shows wrong
filtering or wrong data that the sampler records and heap bytes cannot explain; then the next suspects are the t254/t255 paths (research/10), not these.
If a new capture is ever made for other reasons, nothing to add for these questions; launch settings as in `recorder/README.md` (`VICTORY_TESSERA_TRACK=title`, the default; do **not** use
`TRACK=all`, see STATE.md "The capture stall").

## 5. Recorder changes

None. No build of the recorder was made (no cross build; the user is playing). The patch `recorder/victory-recorder.patch` is unchanged.

## 6. Tool changes (tessera-trace, CPU only)

New module `crates/tessera-trace/src/heaps.rs`; `main.rs` gets three subcommands (`heaps`, `tables`, `writes`). `tessera-proto` is unchanged. Not added to
`--help` text. `cargo clippy -p tessera-trace` shows warnings in the new file (complex type, `chunks_exact`); not cleaned.
