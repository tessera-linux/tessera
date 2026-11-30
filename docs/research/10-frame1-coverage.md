# 10. Frame 1: what the replay path covers, what the dry run finds, what is missing (2026-11-28)

Written under the rule "no GPU work": nothing in this round created a Vulkan device. Run: `cargo build/check/clippy`, three pure
CPU unit tests by name (`lists::local_size_tests::finds_the_local_size`, `lists::table_word_tests::...`), `sh tools/policy-check.sh`,
and `TESSERA_DRY=1 tessera-replay <trace>`. Every number below is **measured** by the dry run unless it says *read-in-code*
(file:line) or *guess*. Trace: `<work>/tessera-traces/20261128-172833/trace-1795876185.tess` (3 frames;
frame 1 = everything up to the first present: 23 executes, 224 recordings). Output of the last run:
`<work>/tessera-data/dry-final-20261128172833.txt` (765 lines; the full tables and the first 20 cases of
every finding kind). Command: `TESSERA_DRY=1 nice -n 19 target/release/tessera-replay <trace>`; measured 69.2 s wall, peak 1,241 MiB
(python `resource.getrusage` of the child), three runs gave identical tables.

## 1. Census of frame 1

"Executed" = becomes host work; "partial" = some forms become host work (what is missing is in the last column); "counted only" and
"ignored" = nothing is done. The status column is `lists::support(op)`, a function with an exhaustive `match` beside
`Translator::call`, so a new opcode cannot be added without a decision. Counts are records of frame 1.

### 1.1 List records (inside the 224 recordings)

| Record | Count | Status | What is missing or approximate |
|---|---:|---|---|
| Reset/ResetX, Close | 224 + 224 | executed | |
| SetPipelineState | 4,619 | executed | |
| SetDescriptorHeaps | 225 | executed | |
| Root constants (4 forms) | 7,993 (compute 445 + 2,418, graphics 5,130) | executed | state of 32 slots x 24 dwords |
| Root descriptor tables (2) | 16,515 | executed | handle becomes a byte offset in a push word |
| Root CBV/SRV/UAV views (4 forms seen) | 6,302 | executed | address in push constants, eight slots |
| SetGraphics/ComputeRootSignature | 3,100 | ignored | |
| RSSetViewports | 110 | **partial** | only the first viewport (all 110 calls have 1) |
| RSSetScissorRects | 116 | **partial** | only the first rectangle (all have 1) |
| IASetPrimitiveTopology | 95 | **partial** | 7 calls of value 17 are not translated (below) |
| IASetIndexBuffer | 135 | **partial** | formats other than 57/42 (none seen: 68 present calls, all 57) |
| IASetVertexBuffers | 58 | executed | |
| OMSetRenderTargets | 146 | **partial** | mip/slice of the view only; 3 views name a format with no Vulkan equivalent |
| OMSetBlendFactor / StencilRef / DepthBounds | 88 / 224 / 146 | executed | |
| OMSetSampleMaskX | 113 | **partial** | 45 calls with a mask that is not all ones: not translated |
| ClearRenderTargetView | 50 | **partial** | rectangles read as the whole subresource (none had rectangles in frame 1) |
| ClearDepthStencilView | 13 | **partial** | same (none had rectangles) |
| DrawInstanced / DrawIndexedInstanced | 209 / 62 | executed | when the pipeline built and bindings resolve |
| DispatchMesh | 585 | executed | |
| Dispatch | 1,773 | executed | |
| DispatchX | 64 | **partial -> now executed** | all 64 carry flags 0x8020 (counted in threads); the replay took the counts as groups until this round |
| ExecuteIndirect | 6,693 | **partial** | 6,332 executed (type 0: 269, type 1: 419, type 2: 1,315, type 10: 4,329); **361 of argument type 105 are not translated** |
| CopyBufferRegion | 30 | executed | all buffer to buffer |
| CopyResourceX | 11 | partial | all texture to texture of equal shape: executed |
| CopyTextureRegionX | 6 | partial | 2 image to footprint, 3 footprint to image, 1 image to image: all forms the replay has |
| CopyMemoryToMemoryX | 0 | executed | |
| Write32/64BitValueBottomOfPipeX | 56 / 32 | executed | a fill between two global barriers; **88 of them name an unmapped page (4.4)** |
| Wait32/64BitValueX | 0 / 29 | ignored | lists run in recorded order |
| Barrier | 921 (1,396 groups) | executed | one global memory barrier per call; no layout transitions |
| ResourceBarrier | 4 | executed | all unordered-access barriers |
| ResolveSubresource | 0 | counted only | none in frame 1 |
| BeginQuery / EndQuery / ResolveQueryData | 11 / 11 / 1 | **counted only** | queries are not replayed (23 records) |
| SyncTopOfPipeX / SyncBottomOfPipeX / Unimplemented | 0 | counted only | none in frame 1 |
| AllocateFromCommandAllocatorX, DriverHintX, RSSetShadingRate, SetPixelShaderDepthForceZOrderX | 66, 6, 60, 61 | ignored | no host meaning |

The output file has one row per opcode (`== census ... ==`). Totals
over all opcodes (frames 1 / 2 / 3+): executed 284,006 / 40,315 / 40,506 (frame 1 includes the 84,246 pipeline creations and
49,067 resource creations), partial 16,585 / 7,553 / 7,542, ignored 4,542 / 3,341 / 3,358, counted only 23 / 23 / 23.

### 1.2 Timeline records (memory, objects, queue)

All memory records, `CreateResource/DescriptorHeap/CommandSignature/Pipeline`, `DefineView/Shape`, `ReleaseObject` are executed
(`world.rs`, `submit.rs apply_object`). `Reserve` of a physical kind (9,033 records, of which most are private) changes nothing:
partial. `CreateQueue/Allocator/List/Heap/QueryHeap/Fence/RootSignature/RegisterPagePool` make no host object (ignored; CreateAllocator 450, CreateList 625, CreateRootSignature 106, CreateQueue 6, CreateFence 5, CreateQueryHeap 5).
Signal (22) and Wait are ignored; Execute (23) and Present (1) are executed. This is `lists::support`.

### 1.3 Draws and dispatches by pipeline kind (frame 1; total 9,386)

| Pipeline kind | direct | indirect | total | would run per the dry check |
|---|---:|---:|---:|---|
| compute | 1,837 (Dispatch 1,773, DispatchX 64) | 1,676 (type 2: 1,315; **type 105: 361**) | 3,513 | 3,152; the 361 type-105 are dropped before any binding |
| mesh + pixel | 499 | 2,900 (type 10) | 3,399 | 3,399 |
| mesh only | 86 | 1,429 (type 10) | 1,515 | 1,515 |
| vertex + pixel | 264 (DrawInstanced 204, DrawIndexedInstanced 60) | 688 (type 0: 269, type 1: 419) | 952 | 947; 5 have no usable render target |
| vertex only | 7 | 0 | 7 | 7 |
| **all** | 2,693 | 6,693 | **9,386** | **9,020 (96.1 %)**; 366 dropped (361 + 5) |

No geometry, hull or domain shader, no amplification shader (measured: the "vertex with GS/HS/DS" and "amplification" kinds have no row).
Indirect commands: every ExecuteIndirect has max_count 1 and no count buffer (6,332 commands the GPU may run). **"Would run" is the dry
verdict (pipeline known, shaders translate, bindings resolve, a target is bound); it does not say the pipeline builds in Vulkan, the
shader converts in dxil-spirv, or the result is right.**

### 1.4 Other classes (frame 1)

- Clears: 50 colour (A2B10G10R10 1, B10G11R11 3, RGBA16F 1, RG16F 1, R16F 2, R16 2, R32F 4, R32_UINT 8, SRGB 1, RGBA8 7, R8 6, and 14 more of
  raw Vulkan formats 101/103/107/13/16/17/7), 1 on an unusable target; 13 depth (D16 9, D32 1, D32S8 3).
- Resolves: 0. Texture copies: 11 + 6 (above), buffer copies 30 (+0 memory to memory).
- Barriers: 921 `Barrier` calls with 1,396 groups, 4 `ResourceBarrier`s: each becomes a global barrier. Images stay in GENERAL.
- Render target / depth binds: 146 `OMSetRenderTargets` (0 colour+depth 39, 1 colour 57+21, 2 colour 1+7, 3 colour+depth 4, 6 colour+depth 14, none 3).
  Views made: 239 colour ok, 96 depth ok, 3 refused (format 115 and 118 have no Vulkan equivalent).
- Descriptor views written in frame 1 (changed slots over 22 heap syncs): buffer SRV raw 249,255, structured 142,312, typed 61,921; buffer UAV
  raw 1,693, structured 7,706, typed 14,131; constant buffer views 127,265; texture SRV 89,464 (+5,084 depth), texture UAV 12,255.
  **Samplers: none. The sampler heap (one shader-visible heap, 128 slots, 22 syncs in frame 1) has no non-zero byte in any slot at any sync, in all three frames
  (measured, `sampler heap bytes` in the output; the page range is mapped and has data). The trace holds 30 console sampler definitions in the view table but no heap slot points at one. Which sampler a slot means is not recorded.**

## 2. The dry check, extended (what runs, `dry.rs`, `dry_mem.rs`, `dry_desc.rs`)

The walk keeps a page table (slot to page id, from the memory records), the set of ids with data (from the Pages chunks; 2.9 GiB read, nothing kept
except the 608 pages that are ever shown inside a descriptor heap), the object table, and the list state. Classes and what each checks:

| Class | Check |
|---|---|
| vertex / index views | address and size against the mapped range, then against the page state (data / no data / unmapped) |
| indirect arguments, count | signature known, one argument of type 0/1/2/10, argument resource known and range inside it and mapped |
| copies, write-value | range against mapped range and page state; resource known; footprint format known; box forms |
| render target / depth views | resource known, a texture, a Vulkan format, flags allow the use, mip/slice in range; pipeline format, count and sample count against the attachments |
| root views | address mapped; page state of the rest of the buffer the replay binds |
| descriptor contents | every changed slot of every heap a recording sets, as `descriptors.rs` would write it (record, resource, buffer range against mapped memory, texture format, layout, conversion) |
| viewport / scissor | NaN, empty, above 16,384, depth range, negative corner; against the render area |
| draws | pipeline never created, kind differs from call, shader did not translate, no heap, no target |

## 3. Findings by class (frame 1 unless said; the file has the first 20 cases of every kind)

### 3.1 Clean

- Vertex buffer views: 58, all mapped; 57 with data on every page, 1 with some pages without data.
- Index buffer views: 68, all mapped, all format 57; 67 fully with data.
- Indirect argument ranges: 6,332 checked, 6,332 fully mapped **with data on every page** (the data is the snapshot's; the title's own compute
  passes overwrite it when the replay runs them, which is the hazard in 5.4).
- Copies: 32 destination and 33 source ranges, all mapped with data on every page; 0 copies name a resource the trace never created.
- Root views: 5,124 addresses outside any buffer resource (one page is bound for them; info), 1 buffer whose later pages have no data; 0 unmapped, 0 zero.
- Viewports: 110 set, all sane, 0 outside the render area; **scissors 5,868 draws all inside the render area**; 0 negative corners and 0 empty
  rectangles in frame 1.
- `(root table handle in neither heap)`, `(view table slot past the host array)`, user-data word index past the stage's words: **0 each** (compute words
  24 and 25 of pipeline 134217737, 2,416 findings before the 48-word change, are gone: measured by `dry3-*.txt` with the new limit).
- Executes with more than 1,021 recordings (the timestamp query pool has 1,024 slots): 0 (largest has fewer; the guard exists now anyway).

### 3.2 Findings

| Class and finding | Count | Reading |
|---|---:|---|
| indirect: argument type 105 not translated | 361 draws | stride 12, compute pipelines; meaning unknown (guess: a dispatch with an extension argument) |
| draw with no usable render target | 5 | `vertex+PS`, direct 4 and indirect 1 |
| pipeline/attachment: colour format differs | 6,353 slot events (draws may have several) | R8G8B8A8_UNORM pipeline vs SRGB view 2,337; slot 3 R16G16_SFLOAT vs R8G8B8A8 1,564 and slot 4 the reverse 1,564; slot 1 625; R32_UINT vs RGBA16F 180; others small. Vulkan wants equal formats (spec, recalled, not looked up); effect on RADV unmeasured |
| pipeline declares more colour targets than the list bound | 3,254 draws (8 vs 1: 652, 8 vs 2: 193, 8 vs 3: 695, 8 vs 6: 1,712, 2 vs 1: 2) | **fixed**: every pipeline and pass now has 8 colour attachments (7.2) |
| pipeline writes a colour slot that is not bound or unusable | 3,252 per frame | slot formats the pipeline gives that the list did not bind; unmeasured effect |
| pipeline declares a depth format, none bound | 192 | |
| viewport set before the last `OMSetRenderTargets` | 5,396 draws | `lists.rs` used to reset the viewport there and apply a full-target default; **fixed** (7.3) |
| topology value 17 | 7 calls | not translated (the old topology stays). D3D12 has no 17; **guess**: the console's rectangle list (research/02 section 3 says rectangle lists exist and need a generated geometry shader) |
| OMSetSampleMaskX not all ones | 45 calls | not translated |
| write-value to a page that is not mapped | 88 (64-bit values, fence-like) | the fill goes to an unbound sparse page; whether it is dropped or faults is **unmeasured** |
| texture memory partly unmapped | 5,490 of 36,310 distinct textures converted | the unmapped part converts as zeros; 64 outside the mapped range; 405 with no data page |
| texture not converted | 7 (layout 0: the console library's choice); 787 are render/depth targets (drawn, not loaded) | |
| descriptor: buffer view of zero bytes | 9,683 slots (12,245 over three frames) | |
| descriptor: format 67, 118, 115 have no Vulkan equivalent | 1,192 / 111 / 3 slots | 67 is R9G9B9E5 in DXGI numbering (recalled) |
| descriptor: UAV of a depth image | 385 slots | refused by `descriptors.rs` |
| descriptor: view with no resource (null views) | 35,024 buffer (dim 1), 4,045 2D, 6,789 3D, 368 acceleration structure (dim 11), others | slot left as zero bytes (see 4.3) |
| descriptor: buffer range outside the mapped range | 26 slots | |
| descriptor: entry missing or stale | 45 slots | |
| **descriptor: slot holds bytes that are not a view record** | **405,652 slots (34.5 % of the 1,174,428 slots the first syncs found changed)** | not zero, no `vVIE` tag; first words such as `00013968 83e6c0f0 80389b0d`. **Guess**: console descriptors the title wrote itself; VIctory's `descriptor::view()` could not see them either. They read as zero on the host. Which draws read them is unmeasured |
| distinct textures converted in frame 1 | 36,310, **10.05 GiB of console texture bytes** | all of them at the first heap sync (see 5.1) |

## 4. The reserved views t255, t254, u253

### 4.1 What they are (read in `vendor/victory-shader/src/emit/shader.rs:16-105`, `lower.rs:3495-3680, 8195-8260`; VIctory `descriptor/host.rs:1303-1330, 2745-2760, 3660-3690`)

research/02 describes them as readers of raw title addresses; that is only `t254`/`u253`. `t255` is something else:

- **t255 (`SLOT_STRIDES`, 24 MiB)**: dword `i` = bytes per element of the buffer view at **view heap slot `i`** (structured: the stride; raw: 1; typed: the format's
  size, with bit 31 for integer formats and bit 30 for signed), then from byte 8 MiB two dwords per slot: the title address of that view (or of an acceleration
  structure). A shader that picks a buffer view at a computed heap index (bindless) reads its element size and its address there. Dry run: **t255 is read by 4,030 of
  frame 1's 9,386 draws and dispatches** (compute 1,789, mesh only 870, mesh+PS 1,371) and by 574 distinct pipelines in the trace.
- **t254 (title memory directory, 16 MiB)** and **u253 (fault notes, 16 KiB)**: console code that reads or writes through raw 40-bit addresses (the ray-tracing structure
  builder and the programs that walk its structures). The directory gives, per 64 KiB of title address space, a host copy number and offset; copy `n` is a raw buffer view
  at heap slot `base + n` (`base` = the user-data word `Other(0x100)`), slot `base` reads zeros and drops writes; a page with no copy is noted in u253. Dry run: read by
  **358 compute dispatches of frame 1** (36 distinct pipelines), the same ones that read the host words `Other(0x100..0x106)`.

### 4.2 What the zero-filled set did and does now

Before this round (*read-in-code*, `descriptors.rs` old line 110-120): the whole descriptor buffer including the system set was zero-filled, so all three bindings were
storage buffer descriptors of 16 zero bytes. `device.rs` forces `robustBufferAccess` off and does not enable `VK_EXT_robustness2`/`nullDescriptor`; so a zero descriptor is
not a valid null descriptor in the Vulkan sense. **Guess, labelled: on RADV a buffer descriptor of zero bytes has zero records, and the scalar/vector buffer load returns 0 without a
fault because buffer instructions check the record count in hardware.** It is not measured and not sourced here. With zeros, `t255` would give stride 0 and address 0 for every slot: a
structured read at index `i` reads element 0, a raw read reads byte 0; wrong data, no fault by the guess.

Now: `descriptors.rs` `SystemBufs` gives every view heap three real host buffers (24 MiB, 16 MiB, 16 KiB; zero filled, 40 MiB of host-visible memory per shader-visible view heap) and
writes three real storage-buffer descriptors for them into the heap's system set (binding offsets from `get_descriptor_set_layout_binding_offset`, new field `VkLayout::system_offsets`).
**t255 is filled for real**: `DescriptorMirror::sync` writes stride word and address for every slot it rewrites (`table_entry`, rules copied from VIctory, including the raw stride of 1
and the integer/signed bits and the acceleration structure address). **t254 and u253 are real zero buffers**, so a read cannot go through a null descriptor; their *content* is the
unimplemented part.

### 4.3 What stays unimplemented, exactly

- **t254 directory content and the memory copies.** To implement: (a) a directory entry per 64 KiB page of the 67.5 GiB range giving a copy number and an offset below 4 GiB; (b) copy
  descriptors (storage buffer over a window of the sparse mirror, at most the device's `maxStorageBufferRange`, **not queried here**) in heap slots `base + 1 ...` of every view heap, i.e. more
  layout slots than the title's heap (the +1 null slot is the first step); (c) the mirror's pages that a shader may touch must be bound before the dispatch: the replay binds lazily by the
  ranges draws and descriptors name, a by-address access names none, so the pages would have to come from u253's notes after a first run (what VIctory does) or from the root views of the
  builder dispatches. Without it the 358 builder dispatches of frame 1 read zero structures; their results (and what reads them) are wrong, not faulting (by the guess in 4.2).
- **Raw console descriptors** in 405,652 slots (3.2): no decoder exists. Needs the RDNA2 buffer/image descriptor layout (not in this repository).
- **Null views**: ~50,000 slots of null views stay zero bytes (not `nullDescriptor` descriptors). Same guess as 4.2.
- **Sampler heaps: no slot is recorded** (1.4). Before this round the host sampler buffer stayed all zero, so every texture sample would have used a zero sampler descriptor. Now every slot of a
  sampler heap starts as one default sampler (linear, linear mip, repeat, no anisotropy; `descriptors.rs` `default_sampler`, marked `// shortcut:`). Whether the recorder can record the slot to sampler
  assignment (VIctory's `CreateSampler` path) is a recorder question; the 30 definitions are in the trace.

### 4.4 Other host-computed user-data words (`RootType::Other`), read by compute draws only

`Other(0x100)` 358 draws, `0x101/0x102` 40, `0x104/0x105` 683, `0x106` 327 (frame 1). They were written as 0. Now: `0x100` = the heap's null slot (the title's largest view heap + 1,
`replay.rs`, `lists.rs push`); `0x101/0x102` = the title address of the view at the table's dword, read from the t255 table; `0x103` = 0 (root views are exact addresses); `0x104/0x105` =
the address in the root view; `0x106` = the thread count along X of a dispatch counted in threads. `DispatchX` with flag 0x20 now converts thread counts to groups by the local size read from the shader's SPIR-V.
Unverified end to end: needs t254 to mean anything.

## 5. What frame 1 needs that is not implemented, ranked by draws affected (frame 1, 9,386 draws and dispatches)

0. **Sampler assignment is missing from the trace: all 128 sampler slots are zero (1.4).** Every draw that samples a texture is affected (draws that read a table with samplers: not counted separately). Worked around with one default sampler; the true sampler of each slot (filter, address mode, comparison, anisotropy) is lost: shadow-map comparison samplers and clamped lookups will be wrong.
1. **All texture views at the first heap sync: 36,310 distinct textures, 10.05 GiB of console texture bytes to convert and upload; every one also gets an image** (device-local memory). Affects every draw that samples. Risk, not a count of wrong draws:
   16 GiB of video memory shared with the render targets (115 targets written in frame 1), the sparse mirror's pool (4.5 GiB default) and whatever else runs. Out of memory shows as an image failure counted by reason
   (`failures_by_reason`), not as a device loss (read-in-code: `Objects::alloc` returns an error). Added `TESSERA_IMAGE_BUDGET_GIB=n` and `TESSERA_NO_TEXTURE_VIEWS=1` for staged runs. **The game must not be running** during a run that makes the images: it holds video memory (not measured).
2. **Indirect arguments are not clamped: 6,332 of frame 1's draws (67 %).** VIctory copies and clamps them on the GPU before use (`<clones>/<private-tree>/crates/victory-gpu/src/indirect.rs:1-30`: "a pass we drop or translate wrongly leaves whatever the memory held, and a draw of four billion
   vertices ... runs until the host resets the display driver"). tessera passes the title's buffer to `vkCmdDraw*Indirect`/`DispatchIndirect` as it is. The arguments come from the title's own compute passes, some of which read
   the t255/t254 tables. A garbage argument can hang the GPU (the incident of 17:14-17:32 shows this machine's reset path). `TESSERA_NO_INDIRECT=1` drops them for the first runs; **the clamp is not written** (needs a small compute shader and a pipeline: a SPIR-V file and about 150 lines, untestable without the GPU).
3. **Raw console descriptors in 405,652 heap slots (34.5 %)**: read as zero. Draws affected unknown.
4. **Format mismatches between pipeline and attachment**: 6,353 slot events, effect unmeasured. Not fixed (Vulkan wants equal formats; making pipelines follow the bound attachment would need one pipeline per attachment format set).
5. **t254/u253 content**: 358 compute dispatches (3.8 %).
6. **`ExecuteIndirect` argument type 105**: 361 compute dispatches (3.8 %), dropped. Needs the argument layout (stride 12).
7. Counted-only: 23 query records (occlusion or timestamp queries the title may read back: not replayed), 7 topology-17 calls, 45 sample masks, 4 draws and 1 indirect draw with no usable target, 88 writes to unmapped pages.
8. Targets: mip 0, layer 0 only in the PNG dump; one target format (raw Vulkan 17, R8G8_SNORM by recollection of the enum) is not converted.
9. A texture is converted once; a texture the title rewrites keeps its first picture (`textures.rs` shortcut).
10. 15 view slots with formats that have no Vulkan equivalent (67, 118, 115) read as zero.

## 6. What was implemented this round

| File | Change |
|---|---|
| `lists.rs` | `support()` (census table); compute shaders may read 48 user-data words, graphics 24 (`push`); host words `Other(0x100..0x106)`; `DispatchX` thread counts to groups with `local_size()` of the SPIR-V; title viewport and scissor kept across `OMSetRenderTargets`; negative scissor corner cut at 0 (VUID, recalled); 8 colour attachments per pass; timestamp slot guard `QUERIES`; colour clears mark the target as written; `TESSERA_NO_INDIRECT` |
| `pipelines.rs` | 8 colour attachments in every graphics pipeline (unused slots UNDEFINED) |
| `descriptors.rs` | `SystemBufs`, t255 table filled in `sync`, `view_address`, `TESSERA_NO_TEXTURE_VIEWS`, default sampler in every sampler slot |
| `device.rs` | `VkLayout::system_offsets` |
| `replay.rs` | layout arrays one slot longer than the title's heap (the null slot); per-submission `abs_*` timestamps |
| `submit.rs` | frame span timestamps (`span_first_ns`, `span_last_ns`); `dump_supported`; dump of D16, integer, RG32, RGBA32 uint, R8G8, B5G5R5A1; `QUERIES` shared |
| `objects.rs` | `TESSERA_IMAGE_BUDGET_GIB`; bytes per pixel and labels of the added formats |
| `stats.rs`, `tessera-replay/src/main.rs` | `FrameReport::gpu_span_ns`; `--frame1`; submission print with start offsets on the GPU clock |
| `textures.rs` | `swizzle_of` visible to the dry run |
| `dry.rs`, `dry_mem.rs`, `dry_desc.rs` | the extended dry check (section 2) |
| `docs/architecture.md` | compute may use all 48 user-data words |

### 6.1 Outputs prepared for the first good frame

- **PNG dump**: `tessera-replay <trace> --frame1` stops at the first present and writes every render and depth target that was drawn to or cleared to `$TESSERA_DATA_DIR/frame1/`
  (name: kind, object index, format, size). The dry run counts **115 targets written in frame 1**; 114 have a converter (colour RGBA8/BGRA8/RGBA16F/RGBA32F/A2B10G10R10/B10G11R11/RG16F/R16F/R16/R8/R32F/R32_UINT/R16_UINT/R8_UINT/R8G8/RG32/RGBA32_UINT/B5G5R5A1,
  depth D16/D32/D32S8), **1 has none** (a colour target of raw Vulkan format 17). Integer targets are scaled by their largest value and floats clamped to 0..1 with no tone mapping: a picture of where the values are. Mips and layers beyond 0 are not written.
- **GPU time**: timestamps already existed (one before the first title draw of each submission, one after the last draw of each recording, `ts` query pool, `timestamp_period` applied). Added: the frame's **span** from the first title-draw timestamp of the first submission
  to the last recording end of the last, and each submission's start offset on the GPU clock. `print_frame` prints two numbers, `gpu busy` (sum over submissions of first-to-last) and `span` (includes the idle gaps between submissions, during which the replay works on the CPU), and
  `print_extra` prints per submission `starts +x ms`, `gpu title`, `gpu total`. With `TESSERA_SPLIT=1` the timestamps are not valid for a frame time (one submission per recording): do not use that run for the number.

## 7. Details of code changes that change replay behaviour

7.1 Compute user-data words: `push` accepted words below 24 for every stage; now below `Layout::COMPUTE_USER_DATA_WORDS` (48) for compute, `USER_DATA_WORDS` (24) for graphics, and says the limit.
7.2 Colour attachments: the pipeline used `num_rt` attachments (8 for 3,254 draws), the pass `rt_count`. Both are 8 now.
7.3 Viewport/scissor: `viewport_set = false` on `OMSetRenderTargets` made `ensure_rendering` replace the title's earlier viewport with the full-target default. The last title viewport and scissor are kept per list and applied when a pass begins.
7.4 Layout arrays are `max title heap + 1` (1,245,185). 7 sets x 1,245,185 = 8,716,295 descriptors against `maxPerStageUpdateAfterBindResources` 8,388,606: the same open question as research/08 (the device refusing the layout), now one descriptor larger.

## 8. Unverified without the GPU

- That RADV accepts the 8.7 M-descriptor layout; that a zero 64-byte host descriptor (null view, the null slot) reads as zero without a fault; that writes to unbound sparse pages are dropped.
- Everything about pipelines: 84,246 pipeline creations of which the dry run knows nothing; dxil-spirv conversion of the 48-word compute shaders (shader agent); the 6,353 attachment-format mismatches.
- That the t255 table is right (rules copied, never read by a running shader); that `get_descriptor_set_layout_binding_offset` for the system set is what the shaders read.
- The default sampler (never run; one `vkCreateSampler`).
- The 8-attachment change (pipelines and passes), the title-viewport re-application, the scissor clamp, `DispatchX` conversion: written by reading, never run. The scene tests (GPU) were not run.
- Whether a draw the dry run calls "would run" renders anything: a dry verdict only says its bindings resolve.

## 9. Card runs, fewest and smallest first (each needs the user's consent; the game and its VRAM use must not be running for B and C)

All with `export DXIL_SPIRV_DIR=... TESSERA_DATA_DIR=<work>/tessera-data`, binary `target/release/tessera-replay`, trace the 172833 one, one run at a time.

**A. Layout, heap, one dispatch** (seconds):
`TESSERA_NO_TEXTURE_VIEWS=1 TESSERA_NO_INDIRECT=1 TESSERA_ADDRS=1 TESSERA_SPLIT=1 TESSERA_MAX_DRAWS=1 tessera-replay <trace> --frames 0`
- Fails with `pipeline layout with 7 mutable heap sets of 1245185 slots`: the device refuses the descriptor count; build the single-set fallback (research/08 gives it). Nothing else is learnt.
- Device created, one dispatch, no loss: layout, heap sizes, system buffers and their descriptors work. Go to B.
- Device lost at the old address `0xffff8000049bf000`: research/08's analysis is wrong. Stop.
- Device lost at a new address: compare with the buffer ranges `TESSERA_ADDRS` prints (the system buffers are new: 24 MiB, 16 MiB, 16 KiB).

**B. Everything direct, no textures, no indirect, split** (about a minute): same variables without `TESSERA_MAX_DRAWS`, `--frames 0`.
Runs 2,693 direct draws and dispatches of frame 1 and the pipelines they name, all pipeline creation errors counted by reason, the render targets, the t255 table. `TESSERA_SPLIT` names the recording on a loss.
- No loss: the null views (zero descriptors), t255, push words, 8-attachment passes work. Read the "dropped because" lines and pipeline failure reasons for what to fix off the card.
- Loss: the recording named is trace recording N; `tessera-trace dump <trace> --list N` and the draw list tell which draw (dry run `TESSERA_DRY_DETAIL`).

**C. Frame 1, indirect on, textures on, one submission per execute** (the run the user waits for): `tessera-replay <trace> --frame1`, optionally `TESSERA_IMAGE_BUDGET_GIB=10`. Produces the PNGs and the GPU time.
- Completes: read `gpu busy` and `span`; look at `frame1/`.
- Image failures by reason (`image failures by reason: ...`): budget or memory; lower or raise the budget and repeat only if the pictures need the textures.
- Device lost inside an indirect draw: the clamp (5.2) is needed; do not retry without it.

Sets of run C worth asking for with B in hand but not before: `TESSERA_NO_INDIRECT=1` with textures (separates the 10 GiB texture path from indirect execution).
