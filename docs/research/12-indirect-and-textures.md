# 12. Indirect arguments, texture reach, attachment formats, preflight, timers (2026-11-28)

No GPU work in this round: no Vulkan device was created. Run: `cargo check/clippy/build`, the CPU unit tests
`indirect::tests::*` and `reach::tests::*` by name, `sh tools/policy-check.sh`, and `TESSERA_DRY=1 TESSERA_DRY_FRAMES=1
tessera-replay <trace>` (three runs, 55 to 64 s wall, peak 1.2 GiB, `nice -n 19`). Trace: `.../20261128-172833/trace-1795876185.tess`,
frame 1 = up to the first present. Outputs: `<work>/tessera-data/dry12-{a,b,c}-frame1.txt` (c is the last).
Labels: **measured** (the dry run or a command named), **read-in-code** (file:line), **sourced** (URL), **guess**.

## 1. Indirect arguments

### 1.1 Which of the 6,332 are CPU data and which GPU-written (measured, `dry12-c-frame1.txt`, "indirect arguments: who can write the range first")

| type | commands | argument range overlaps a buffer created with the unordered-access flag | CPU-only |
|---|---:|---:|---:|
| 0 draw | 269 | 269 | 0 |
| 1 indexed draw | 419 | 419 | 0 |
| 2 dispatch | 1,315 | 1,315 | 0 |
| 10 mesh dispatch | 4,329 | 4,329 | 0 |
| 105 dispatch (single-pass) | 361 | not in this table: the dry check did not count them before this round | |

All 6,332 argument ranges lie in buffers with the UAV flag (313 such buffer ranges exist in frame 1; 314 unordered views in heaps, 81 root
unordered views, 40 copy or fill destinations were seen). Every range is "mapped, every page has data" in the snapshot, so the snapshot
bytes exist; they are what the title had before its own GPU passes ran (stale, not what the GPU will read). **Consequence (measured): in
frame 1 the CPU path of 1.2 reads nothing; the GPU clamp carries all 6,332 (6,693 with type 105).** The arguments of the CPU path
(vertex and index counts, instance counts, group counts) therefore cannot be ranged from this trace: "records decoded: 0". What the dry run
can range, and the limits chosen, are below; the GPU-written values are only observable on the card (the clamp counts what it emptied or
shortened, printed after each submission: `tessera: indirect GPU clamp: ...`).

Rule for "CPU-only" (implemented in `lists.rs execute_indirect`, read-in-code): no copy, fill or footprint copy into the range earlier in the
same submission, no root unordered view on a buffer holding it (`indirect::WrittenSet`, cleared at each `Execute`), and no buffer created with
the UAV flag overlapping it (`Objects::uav_buffers`, whole run). D3D12 allows shader writes only to resources with the UAV flag, so the rule is
sound for D3D12 semantics. **Holes (not measured):** a placed resource without the flag aliasing memory a UAV resource writes (covered
only by address overlap with flagged buffers), and console shaders writing through raw 40-bit addresses (the `t254`/`u253` path: 358
dispatches in frame 1, whose copy descriptors are not implemented, so today they write nothing).

### 1.2 Decision: where the clamp happens

- **CPU path** (`indirect_cpu`): read the records with `World::read_lenient` at translation time, bound them with `indirect::clamp`, issue
  direct `vkCmdDraw/DrawIndexed/Dispatch/DrawMeshTasks`. The GPU never reads the title's argument bytes. Only when the range cannot be
  written first, there is no count buffer, and `max_count <= 64`.
- **GPU path** (`indirect_gpu`, `shaders/indirect_clamp.comp`, words in `src/indirect_spirv.rs`): end rendering, global barrier, one compute
  dispatch (64 lanes per group, `max_count` lanes) copying the records into a 16 MiB scratch ring (`ClampKit`, host-visible buffer, addressed by
  device address) with the limits applied, global barrier, re-bind the title's pipeline and push constants, then `vkCmdDraw*Indirect` /
  `DispatchIndirect` on the scratch copy. The title's argument and count buffers are untouched. A count buffer's count is applied by the shader
  (records past it become empty). Records over a per-submission work budget become empty.
- `TESSERA_INDIRECT=auto|gpu|cpu|off` (default auto; `TESSERA_NO_INDIRECT` still means off).

Unverified without the GPU: the shader has been compiled by glslang and passes `spirv-val --target-env vulkan1.3` (measured, at
generation), and its constants are compared with the Rust ones by a unit test; it has never run. Needs `shaderInt64` and buffer device
addresses (the device enables every feature the driver reports; `bufferDeviceAddress` is required by `device.rs:188`; `shaderInt64` on RADV: guess).

### 1.3 Limits (`indirect.rs`, same numbers in the shader) and why

| limit | value | why |
|---|---|---|
| elements per instance (vertices or indices) | record empty at >= 2^23 | VIctory `indirect.rs` `MOST_DRAW` (a slot the title has not filled: its window checker found 90 of 2^24 in one list); our dry run cannot confirm (no CPU data) |
| vertex instances of one record | instances cut so count x instances <= 2^26 | VIctory `indirect.rs` (same constant) |
| dispatch groups | x <= 2^20, y and z <= 65,535, x*y*z <= 2^20, else empty | VIctory: legitimate tile lists of 115,200 groups in x; 65,535 is the Vulkan minimum `maxComputeWorkGroupCount` per dimension (recalled, not looked up) |
| mesh dispatch | x <= 65,535, y and z <= 65,535, total <= 2^20, else empty | VIctory forces y = z = 1 for the console's one-dimensional mesh dispatches; this build keeps y and z (guess that the console's are 1: unmeasured) |
| work budget per submission | 2^29 units (dispatch group 64, mesh group 128, vertex instance 1); `TESSERA_INDIRECT_BUDGET_LOG2` | VIctory uses 2^27 for a 16 ms frame; one `Execute` of the title is of the same order (guess), so four times the headroom. **A guess, not measured**: the GPU path may cut legitimate work if a submission needs more |

All of these "cut legitimate work beyond them; raise them if the title needs more" (shortcut markers in `indirect.rs`).

### 1.4 Argument type 105

Read in the old codebase: `<clones>/<private-tree>/crates/victory-gpu/src/list.rs:1885-1912`: "the console's single-pass dispatch, type 105
(stride 12: the three group counts; its flags live in the signature, the title passes none), run as a plain dispatch"
(`const DISPATCH_SINGLE: u32 = 105; kind = DISPATCH`). Implemented the same way: `Kind::from_type(105) = Dispatch`, stride at least 12. The
signature's field words (`ArgDesc.fields[1..4]`, which hold the flags) are not read by tessera; **unverified**: that they are zero for
the trace's 361 commands (the old note says the title passes none). The dry run and `lists::support` now count type 105 as run.

## 2. Texture residency

### 2.1 The rule (`reach.rs`) and its measurement

Before: 36,317 distinct textures (10.05 GiB console bytes, 9.91 GiB host estimate) were created at the first heap sync (measured, rule
"whole heap" below). Now a texture view slot is written only when a bound table reaches it:

- per draw and dispatch: for each root table the shader reads (`UserData` of kind `Table`), slots `[first, first + extent + margin)` of the bound
  view heap, `extent` = one past the highest slot offset the shader's native layout names in that table (`UsedResource::table_offset_dwords / 8`,
  read with `victory_shader::native_programs`, no translation), `margin` = 64 (`TESSERA_TABLE_MARGIN`);
- a shader whose layout names the whole resource heap (`RootType::ResourceHeap`) reaches the whole heap, **after** the windowed ones are written;
- slots are written lazily: a texture slot nobody reaches yet is deferred (kept with its words) and written at the sync after a draw reaches it;
- a hard budget `TESSERA_TEXTURE_BUDGET_GIB` (default 6): the host estimate of each distinct texture is charged once; past the budget the slot
  stays a null descriptor (zero bytes) and is counted (`tessera: textures reached by draws: ...` after every sync). **Not a 1x1 image**: a
  placeholder image would need a view of the right type and mips for every use; a zero descriptor is the null descriptor RADV defines (research/11).

Measured by the dry run (`dry12-c-frame1.txt`, "texture reach rules", distinct textures reached through texture views, frame 1):

| rule | slots in windows | textures | console bytes | host bytes | sampled render/depth targets (host) |
|---|---:|---:|---:|---:|---:|
| declared extent only | 82,974 | 451 | 0.71 GiB | 0.70 GiB | 207 (1.02 GiB) |
| **declared extent + 64 (chosen)** | 120,088 | 476 | 0.74 GiB | 0.73 GiB | 210 (1.03 GiB) |
| fixed window 256 | 138,618 | 485 | 0.76 GiB | 0.75 GiB | 223 (1.07 GiB) |
| fixed window 4096 | 421,027 | 512 | 0.80 GiB | 0.79 GiB | 241 (1.08 GiB) |
| whole heap (the old behaviour) | 1,245,184 | 36,317 | 10.05 GiB | 9.91 GiB | 790 (3.06 GiB) |

The table windows reach 451 to 512 textures whatever margin is used, so the result is not sensitive to the margin (measured: 4 margins
within 13 %). **But 11,778 of the 27,679 draws and dispatches with a table use a shader that names the whole resource heap (measured)**:
those reach every slot, and the whole-heap row (36,317 textures, 9.9 GiB) is what they can reach. The budget is what stops them: windowed
textures first (about 0.73 GiB), then the rest of the heap in slot order up to 6 GiB. **Which textures such a shader really samples is not
known from the trace**; this is the weak point of the rule (the picture is wrong where a wide shader samples a texture that came after the
budget ran out, and a texture reached only by window is right). A lower budget is safer for the card and worse for the picture:
`TESSERA_TEXTURE_BUDGET_GIB`.

### 2.2 VRAM estimate for run C (frame 1, estimates, none measured on the card)

| item | GiB | basis |
|---|---:|---|
| textures, windowed rule | 0.73 | table above, host bytes of the converted rows (driver padding of the tiled layout unmeasured) |
| textures, wide shaders added, budget-capped | up to 6.0 | `TESSERA_TEXTURE_BUDGET_GIB` default |
| render and depth targets written in frame 1 | 0.86 | 117 targets, every mip and layer, D32S8 as 8 bytes (dry summary line) |
| sampled render and depth targets, worst case | up to 3.06 | whole-heap row; contains the 0.86 above (guess: mostly the same targets) |
| view heap host buffer and system buffers | 0.12 | 76 MiB + 40 MiB, host-visible, may sit in system RAM |
| sparse mirror and pool (class S) | 0 of VRAM | host-visible, host-cached pool memory (read-in-code `tessera-pool/src/lib.rs:346`: HOST_VISIBLE|HOST_CACHED preferred); 4.5 GiB of system RAM at most |
| indirect scratch ring and budget words | 0.016 | 16 MiB + 256 B |
| **total, worst case** | **about 10 GiB of 16 GiB** (6.0 + 3.06 + 0.12 + small), **about 2 GiB** with windows only | the desktop's own use is not included and was not measured |

The old path would have needed 9.9 + 3.06 = about 13 GiB of images alone.

## 3. Pipeline attachment formats

Vulkan, **sourced** (`https://registry.khronos.org/vulkan/specs/latest/validation/validusage.json`, read today):
`VUID-vkCmdDraw-colorAttachmentCount-06179` (pipeline `colorAttachmentCount` equals `VkRenderingInfo::colorAttachmentCount` unless
`dynamicRenderingUnusedAttachments` is enabled), `-dynamicRenderingUnusedAttachments-08910` (each non-null attachment view's format equals the
pipeline's `pColorAttachmentFormats[i]`) and `-08912` (a null attachment view needs UNDEFINED in the pipeline). The feature is not enabled
(`device.rs`: only the 1.1/1.2/1.3, descriptor buffer, mutable type and mesh features are chained). The 6,353 format mismatches
(R8G8B8A8_UNORM pipeline vs SRGB view 2,337, slot 3 RG16F vs RGBA8 1,564, slot 4 the reverse 1,564, ...) are therefore invalid usage. What RADV
does with it: **guess**, no source read and nothing measured (neither a hang nor a wrong picture can be ruled out).

Implemented (`pipelines.rs`, `lists.rs`): a graphics pipeline is built per `AttachKey` (the view format bound to each of the 8 colour slots,
UNDEFINED where none, and the depth format) through `Pipelines::get_variant`; the base build now only translates the shaders and returns a
null `VkPipeline` for graphics. A slot the title's pipeline does not write (format UNKNOWN, slot beyond `num_rt`, no pixel shader) keeps the
bound view's format and a colour write mask of 0, so the picture there stays. Depth and stencil tests, depth bounds and rasterizer discard
follow the bound depth format as well as the title's declaration. Sample counts are not part of the key (see hazards). The `pipelines` tool
builds the variant for the formats the title declares.

## 4. Formats 115 and 118 (the 181 pipelines and the image formats)

Read in the old codebase (`<clones>/<private-tree>/crates/victory-gpu/src/resource.rs:137-150, 253-259, 262-275, 552-560`): **115 is B4G4R4A4_UNORM**
(2 bytes, "B5G6R5, B5G5R5A1 and B4G4R4A4 store blue in the low bits", `capture.rs:591`); **118 is the console's D16_UNORM_S8_UINT**
(118 to 120: 16-bit depth with 8-bit stencil and its two plane views, "3 bytes per texel"); the old codebase stood in the 24-bit depth
formats 45 to 47 for them because the PC has no such format. Mapped in `objects.rs vk_format_for`: **115 to `A4R4G4B4_UNORM_PACK16`**
(DXGI lists channels from the least significant bit, which is Vulkan's A4R4G4B4; core in Vulkan 1.3; renderable on RADV: guess) and **118
to 120 to `D32_SFLOAT_S8_UINT`**, the stand-in already used for 44 to 47 (RADV has no D16S8: guess, as for D24S8 in the same function). The
dry run's "format 118 / 115 has no Vulkan equivalent" findings are gone (measured, `dry12-b/c`). Not changed, **suspect, unverified**: formats 85
and 86 map to `B5G6R5_UNORM_PACK16` and `B5G5R5A1_UNORM_PACK16`; by the same naming rule they would be `R5G6B5` and `A1R5G5B5` (recalled, not
checked); nothing in frame 1's output depends on it that I can name.

## 5. Preflight

`tessera-replay <trace> ...` (not `TESSERA_DRY`) runs `dry::run_frames` for the requested frames before the device is made
(about a minute for frame 1). It prints every finding kind that can hang the card and exits **3** unless `TESSERA_FORCE=1`
(`TESSERA_PREFLIGHT=0` skips it). Classification (`dry::classify_finding`, a kind not listed counts as hang-capable):

| class | finding | reasoning |
|---|---|---|
| **can hang** | root view address 0 or outside the mirror | the address is passed to the shader; a page fault there is the research/08 failure (measured: ring timeout) |
| **can hang** | pipeline and attachment sample counts differ | invalid usage; effect on RADV unmeasured; not part of `AttachKey` |
| **can hang** | render target view of a resource whose flags forbid the use | invalid usage (missing attachment usage); effect unmeasured |
| **can hang** | viewport NaN, empty, oversized | invalid usage; effect unmeasured (guess: no pixels) |
| **can hang** | any kind not classified | refuse by default |
| picture only | every `descriptor not written` reason (null view, zero-byte view, no Vulkan format, depth UAV, not a view record) | slot stays a zero null descriptor: sourced research/11 section 1 item 4 |
| picture only | pipeline/attachment colour format or count differs | variants built for the bound formats (section 3) |
| picture only | write to an unmapped page | skipped by the replay; an access to an unbound sparse page is safe per the spec: `chapters/sparsemem.adoc` ("accesses are considered safe", sourced) |
| picture only | copy or indirect range outside the mapped range or a dropped call (no target, no pipeline, shader did not translate, topology, scissor, texture not converted) | the replay drops the call before the GPU |
| picture only | CPU indirect argument out of range | the clamp empties it |

Measured: frame 1 has **no** hang-capable finding (`dry12-c-frame1.txt` "findings by kind": 19 kinds, all `[picture only]`), so the real
frame-1 run starts without `TESSERA_FORCE`. The preflight's own run on frames 2 and 3 was not done.

## 6. Timer bug (the card run's `gpu busy 3796738 ms`, `NaN`, `0.003 ms`)

Read-in-code (`submit.rs`, `lists.rs`): the pool is reset by `vkCmdResetQueryPool` in the first command buffer of the submission and the
first-draw and per-recording stamps are written by later command buffers, with **no barrier between the reset and the writes**. The reset is a
transfer-stage operation; without a dependency a write may run before it and be wiped by it. That fits the measured pattern (runB-frame1: of 23
submissions only 5 read "available" first-draw stamps, in no relation to draw counts; one first stamp was "available" with value 0, which turned
into the 3.8e12 ns difference and the `starts +3796752 ms` offsets; `gpu total` of 0.002 ms for 890 draws is the end stamp also wiped or written
before the work). **That this is the cause is not proven** (no run with the fix); it is the one hazard the code shows. Changes: a global memory barrier
after the reset and before stamp 0; a stamp counts only when the driver reports it available **and** its value is not 0; a recording-end
stamp counts only if not earlier than the first; the pair of a submission (title span, whole submission) is printed only when both stamps are
valid, otherwise `n/a`; `gpu busy` and `span` sum or span only valid pairs. Not changed: stamps stay `ALL_COMMANDS` (bottom of pipe); the
1,024-slot guard is unchanged (frame 1 has at most 32 recordings per submission, measured above). To check on the card: every submission
that issues draws prints two numbers, and a submission without draws prints `n/a`.

## 7. Items from research/13 (samplers, heap slots, unmapped writes)

1. `dry_mem.rs in_heap` compared the page start with the heap range; fixed to compare the page range. Measured after the fix: the dry
   run sees **54 of 128 sampler slots non-zero** (was 0), 665 page ids kept (was 608). `replay.rs` / `descriptors.rs` have no keep set (they
   read the live pool pages through `World::for_each_part`), so the real path never had this defect (read-in-code).
2. Heap samplers: `descriptors.rs sync_samplers` already decodes the 12 bytes at `start + 16 * i`, `ViewRecord::Entry`, `DefineView` kind 4 (27
   console words) and keeps the default sampler only for empty slots or invalid records (read-in-code; it never saw a record on the card
   because the dry run, not the replay, had the page bug; **not run on the card**). Immediate samplers of shader containers: `pipelines.rs`
   builds the layout with `immediate_samplers` of the stage usage (`dev.layout(imm)`); static samplers of root signatures are not used (the
   shader carries its own): both unverified on the card.
3. Free-list links and buffer data in view heap slots: a slot with no `vVIE` record is a null descriptor and its memory is only read
   (`write_descriptor` writes the host buffer, never title memory); the reason is noted as "free-list link" or "buffer data" instead of a
   generic unsupported record. The slot index 163,840 and the link rule are research/13's; only words 0..2 are available to the replay.
4. Writes to unmapped pages: `write_value` skips them and counts "a write to an unmapped page was skipped" (`World::fully_shown`).
   `Wait64BitValueX` was already ignored (lists run in recorded order), so it is satisfied.
5. No binary in the tree: the SPIR-V is a Rust array generated from `shaders/indirect_clamp.comp` (regeneration command in the header of
   `src/indirect_spirv.rs`); `tools/policy-check.sh` is clean.
6. `crates/tessera-trace/src/heaps.rs` clippy warnings fixed (type alias, `as_chunks`, collapsed `if`, `sort_by_key`).

## 8. Hang-capable classes left open

- Argument values of the 6,332 GPU-written records are unknown until the clamp runs on the card (the clamp is the mitigation; never run).
- The clamp's own correctness and its cost (one extra barrier pair and compute dispatch per indirect command: 6,332 of them; **the GPU time
  of a frame with them is inflated**; batching consecutive commands into one clamp pass is not written).
- Raw 40-bit address writes (`u253`/`t254`) bypass the "can the GPU write this range" test.
- Sample count mismatches and attachment usage flags (section 5).
- Wide-shader texture reach is budget-limited, not exact; shaders that index tables past `extent + 64` read null descriptors (zero),
  which the research/11 reading says is safe (sourced from Mesa source reading, not measured).
- Variant pipelines: the creation of ~1.5k to several thousand more Vulkan pipelines is unmeasured (compile time and memory).

## 9. Card runs, fewest and smallest first (each needs the user's consent; one at a time; the game must not run)

All with `export DXIL_SPIRV_DIR=... TESSERA_DATA_DIR=<work>/tessera-data`, binary `target/release/tessera-replay`,
trace 172833. Runs A and B of research/10 are done (coordinator, exit 0, no loss).

1. **Textures only, no indirect** (separates the 6 GiB texture path from the indirect path): `TESSERA_INDIRECT=off tessera-replay <trace> --frame1`.
   Preflight adds about a minute. Watch the `tessera: textures reached by draws:` lines (charged GiB, refused over the budget) and the image
   failures by reason. Lower `TESSERA_TEXTURE_BUDGET_GIB` (for example 2) first if the card is shared.
2. **Indirect only, no textures, split**: `TESSERA_NO_TEXTURE_VIEWS=1 TESSERA_SPLIT=1 TESSERA_INDIRECT=gpu tessera-replay <trace> --frame1`.
   Runs the GPU clamp on all 6,332 (and the 361 of type 105 are now run too). On a loss `TESSERA_SPLIT` names the recording. Read the
   `indirect GPU clamp:` lines: records looked at, emptied as out of range, emptied for the budget, shortened.
3. **Run C**: `tessera-replay <trace> --frame1`. The pictures and the GPU time (the timers are fixed in code, unverified: every submission
   with draws should print two numbers, `n/a` otherwise).
4. Only if 3 shows the cost of the clamp passes dominating: batching of the clamp (not written).

Unverified in all of them: the variant pipelines (creation failures are counted by reason in the pipeline failure list), the deferred
descriptor writes, the budget accounting, the barrier fix for the timestamps.
