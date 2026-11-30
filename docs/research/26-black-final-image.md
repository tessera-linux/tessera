# 26. Why the presented image of frame 1 is black: the data-flow chain (2026-11-28)

Labels: **measured** (command and output named), **read** (code, file named), **guess**. Written by an agent that must not use the
GPU: nothing here was run on a device. The CPU-only dry walk was run (`TESSERA_DRY=1`, about 68 s each) before the game run began;
edits made after that are marked "not yet run". Trace: run 3, `trace-1795876185.tess`, frame 1 only. Dumps of the last card run
(`tessera-data/frame1/*.png`) were read with a script (`flat.py`, kept out of the tree) and by eye; nothing was copied into the tree.

## 1. The tool: `TESSERA_DRY_FLOW=1`

`TESSERA_DRY=1 TESSERA_DRY_FLOW=1 TESSERA_TEXTURE_BUDGET_GIB=3 TESSERA_DRY_FRAMES=1 tessera-replay <trace>` adds a section "data flow of frame 1"
(`crates/tessera-render/src/dry/flow.rs`). Read in code:

- A **node** is every draw, dispatch, clear, copy and memory-value write of frame 1 in trace order (measured: 9,584 nodes for the 9,386
  draws and dispatches plus 198 clears, copies and writes).
- A node **writes** its render and depth targets, clears, copy destinations, root UAVs and the UAV descriptors its shader names; it **reads**
  shader/constant descriptors, root views, copy sources, indirect arguments and the reserved views t254/t255/u253.
- Descriptor reads are the slots a shader's native layout names statically in its tables (`reach::Tables::used`, new), resolved through the
  table handles of the draw and through the heap contents at the sync of that execute (the real replay's own moment). An index a shader adds at
  run time is not enumerated: a draw whose shader names the whole resource heap is marked "wide" (measured: 7,831 such edges; they are the reads
  this graph cannot see, listed per recording in the report).
- Texture accesses are keyed by the host image the replay makes: one image per `ObjectId` (`objects.rs image`) or one per placed view
  (`placed_image`). Both are also entered per 64 KiB page with their byte range, so a read of one name over memory another name wrote is found.
- Each read gets a class: host image written earlier under the same name / **alias** (different name, same memory) / target never written
  before the read / CPU-converted from title memory (with or without data, convertible or not) / null slot (with the reason) / buffer written
  earlier by the GPU / buffer with data / buffer range without data and no GPU writer / reserved buffer / wide heap.
- The texture budget is emulated with the real rule (windows of declared extent + 64, changed slots in slot order, whole-heap pass for wide
  shaders, refused slots not retried; `descriptors.rs sync`). **Measured check**: the emulation refuses 24,274 distinct textures (24,635 null
  slots) at 3 GiB; the real run C printed 24,620 refused. The 1.4 % difference is the emulation's ordering (guess), so null-budget edges below
  are right to about that much.
- Report parts: edges by class; the chain from the presented image by image and by node depth; the nearest and the earliest wrong edges; every
  recording in time order with the measured content of the images it reads and writes; every target written, its readers and its broken
  inputs. Extra switches: `TESSERA_DRY_FLOW_NODES=9534,23.12` (all edges of nodes or of an execute.record), `TESSERA_DRY_FLOW_TARGET=<index hex>`,
  `TESSERA_DRY_FLOW_ITEMS=n`, `TESSERA_DRY_FLOW_CONTENT=<file>` (the `content` lines below), `TESSERA_DRY_FLOW_AT=<tag>` (use only lines with that `at=`).
- The replay prints the content measure the report reads: `TESSERA_FLOW_MEASURE=1` prints, at every present, one line per target drawn to:
  `content <kind>-<index> <format> <w>x<h> diff=<share of pixels that differ from the commonest value> distinct=<n> commonest=<RGBA8> at=present<k>`.
  `TESSERA_FLOW_WATCH=0x2,0x1332,...` prints the same line for the named resources after **every submission** (`at=submission<n>`), which
  places in time where a chain image turns flat. The dry run can read the lines back (`TESSERA_DRY_FLOW_CONTENT`), so a card run's text output
  is enough to redo the whole analysis on the CPU.

## 2. Measured: the frame as a graph

From `<scratch>/flow8.txt` (the dry run with the content of the last card run's PNGs; content measure by `flat.py`: 83 of the 115 dumped
targets hold exactly one RGBA8 value, the brief said 84):

| Class of read | Edges |
|---|---:|
| host image written earlier (same name) | 28,198 |
| buffer written earlier by the GPU (mirror) | 92,758 |
| buffer with data, no GPU writer | 42,120 |
| CPU-converted from title memory, data present | 20,809 |
| reserved t255 (filled) | 4,030 |
| wide-heap shader | 7,831 |
| **CPU-converted, pages without data (zeros)** | 11,094 |
| **buffer range without data, no GPU writer (zeros)** | 8,359 |
| **null slot: texture budget** | 4,765 |
| **null slot: view with no resource** (title's own nulls; dimension 1/4/8/11) | 1,923 / 213 / 167 / 40 |
| **null slot: format 67 has no Vulkan equivalent** | 1,757 |
| null slot: buffer view of zero bytes | 180 |
| **target image never written in the frame** | 2,771 |
| **target image read before its first write in the frame** | 257 |
| **reserved t254/u253 (zeros)** | 716 |
| null slot: UAV of a depth image | 9 |
| **alias (same memory, other name)** | **0** |
| **buffer view over memory an image wrote** | **0** |

**Correction found later in the same session (measured, `<scratch>/flowB.txt`)**: the table's "alias = 0" was an artefact. Every alias
was hidden behind the format-67 null slots. With format 67 mapped, **1,737 reads** appear whose host image is a separate one while the
memory was written earlier under another name, and all 41 distinct pairs have the same shape: a **placed view of format 67 (R9G9B9E5) over the
address and size of an R32_UINT texture resource that compute wrote as a UAV**, e.g. 785 reads of `placed shape 510 fmt 67 128x128` over
`res 0x10b3 fmt 42 128x128`, 181 and 86 reads over the 2560x1440 targets `0x2c2` and `0x2c7`, 180 and 120 over `0x299` and `0x29a`,
62 over a 2048x2048 `0x1298`. (The title packs RGB9E5 by hand in R32_UINT and samples the same memory as RGB9E5.) The replay serves such a read with
`placed_image`: a **separate image converted once from the snapshot memory** (zeros, no bytes) instead of the image the compute wrote. So candidate (d) of the brief **is real**,
for placed views, in exactly this form (no other form was found: no resource-to-resource alias, no buffer over image memory: 0 edges each).
Its consumers are on the HDR path (the format-67 slots of node 9450 at exec 22 rec 28 and the passes around it).

Candidate (c) (GPU writes reaching later readers): 92,758 buffer reads are served by earlier GPU writes through the mirror and 28,198 image reads by earlier
image writes. Whether the mirror pages under them are bound is a replay property; the report counts the one case the code makes impossible:
GPU-writable ranges above the 128 MiB cap of `materialize` that hold data-less pages (`GPU-writable buffer ranges over 128 MiB ...` line; **not yet run**,
added after the last dry run).

## 3. The chain from the presented image (`ObjectId(83886082)` = resource 0x000002, 3840x2160 R8G8B8A8)

Image level, from `flow8.txt` ("chain by image") and `TESSERA_DRY_FLOW_NODES` dumps. Content = share of pixels that differ from the commonest value (PNG measure).

```
0x000002  3840x2160 RGBA8      flat (all 00000000)   written by 2 nodes: 23.20 and 23.23 (last node 9580, DrawInstanced, full-screen)
  reads 0x130c  3840x2160 RGBA8     flat (00000000)        host image written earlier (37 nodes, exec 23 rec 22)
  reads 0x1355  2560x1440 A2B10G10R10  flat (000000ff)     host image written earlier (1 node: 9534, exec 23 rec 12, full-screen draw)
  reads a placed 64x64 R16 texture (CPU-converted, data present), 2 buffers (ok)
0x130c (UI target): cleared, then 36 draws of 3840x2160 (31 indexed, 5 non-indexed) with depth 0x130d (flat as well). 5 of the 36 read a texture the budget left null.
    The other 31 have no broken edge in the graph. All 36 would run (dry verdict). The target is flat and the depth target is flat.
0x1355 (scene composite): node 9534 reads
    0x1b1   2560x1440 B8G8R8A8   NEVER WRITTEN in frame 1; its title memory has no bytes in the trace   (BAD)
    0x1332  2560x1440 RGBA16F    HDR scene colour: 57 distinct values, 0.04 % of the pixels differ from the commonest   (written by 22.28/22.30)
    0x13    2560x1440 D32S8      depth, live (0.74)
    0x1343, 0x1341, 0x1345 ... bloom/blur chain: 69 / 20 / 1 distinct values
    0x1f3   1x1 RGBA32F          flat, "read before its first write" by 33 nodes of the G-buffer pass; written late (23.0, node 9485)
    plus 12 more ok image reads, 6 buffers
0x1332 (HDR): written by compute node 9456 (exec 22 rec 28, 2 dispatches) from
    0x13 (live), 0x113c (live, 7,587 values), 0x1330 (output of node 9455 from 0x11a8, the lit/albedo image), 0x0e (RGBA16F, 80 values, 0.01 %),
    0x12e0 (flat), 0x19f; BAD inputs: 0x1a2 and 0x1a0 (2560x1440 R8 with no bytes in the trace), 0x1f2 (1x1 RGBA32F never written, no bytes),
    7 null views the title itself left empty (a view with no resource: dimension 4)
```

Where the picture is lost (PNGs, described in words only):

- **Last targets on the chain that have content**: `0x11a8` (RGBA8_SRGB 2560x1440: a figure in a cap and tank top at a railing against a pale ground, trees and
  dark water in the right half; its values are saturated, most of the frame white), `0x113c` (RG16F 2560x1440, 7,587 values, 9.7 % non-flat),
  depth `0x13` (74 % non-flat), the G-buffer set `0x11a5`-`0x11a7` (43 / 73 / 67 % non-flat; only 0x11a8 is lit-looking).
- **First flat on the chain**: `0x1332`, the HDR scene colour: black, with a few bright specks in the middle at the figure (57 values, 0.04 % of pixels).
  Everything after it is flat: `0x1355` (one value), `0x130c`, the presented image. Parallel: `0x0e` RGBA16F 2560x1440 (80 values) is nearly empty too.
- So the geometry and G-buffer passes work (as the brief says) and **the first collapse is the lighting/exposure compute at exec 22 rec 28
  (node 9456)**, which turns live G-buffer inputs into an almost black HDR image. The graph says its static inputs are mostly fine; the
  broken ones are listed above.

## 4. What the graph shows is wrong, most upstream first

Each item is measured by the dry flow unless marked guess.

1. **Inputs the trace does not hold (history).** 51 distinct render-target images are read before any write in frame 1 (2,743+ reads);
   21 of them (2,743 reads) lie over memory that is mapped but has **no bytes in the trace**, and their layout field is 0 ("the console library chose
   the layout", so they could not be converted anyway). 6 have data and a convertible layout (12 reads). Also 11,094 reads of non-target textures and 8,359 buffer
   reads lie over memory without bytes and nothing in frame 1 writes it first (a 2560x1440 R8 `0x1a0`/`0x1a2` is read by the HDR compute). These
   are state a previous frame produced (guess: temporal history, exposure, persistent GPU-built buffers). The trace's snapshot does not carry
   GPU-only memory (consistent with "TRACK=title", `docs/STATE.md`; the cause of the gaps is a guess, the absence of bytes is measured). Two 1x1 RGBA32F targets
   (`0x1f2` never written in the frame, `0x1f3` written late at 23.0 and read earlier) are read by the G-buffer and the lighting passes; whether their memory has bytes was not looked up per image. **Guess, labelled**: they are exposure values; an exposure of 0 would
   black the HDR image and then the final one. Not established. It is also why frames 2 and 3 can differ from frame 1: they read what frame 1 wrote.
2. **Null slots the replay makes**: texture budget (4,765 edges; 5 of the 36 UI draws; 5 reads at depth 1 of the chain, 320 at depth 2, 960 at depth 3);
   format 67 (1,757 edges, now classed as the placed-view alias above; includes 625 at depth 3 and the HDR chain's own inputs at 22.28: `SRV slot 1040132`, `1040111`); view with no resource (title nulls: expected null, nothing to fix);
   UAV of a depth image (9).
3. **Reserved t254/u253 zeros** (716 edges, 358 builder dispatches per research/10): wrong, not on the shortest path of the final image.
4. The title's own descriptor words that are not view records (405,652 slots, research/10) are not in this graph: an unenumerated class.

The whole-closure table (per flat target: which broken classes its writers read) does **not discriminate**: every class appears in flat and non-flat
targets at similar rates (e.g. the budget class in 10 of 83 flat targets' own writers; history in 12). Reason: the closure of the
HDR and later images is 6,000 nodes and nearly every class is in it. So no single broken edge class "explains" the 83 flat targets, and the report says so
instead of claiming it (`flat with NO bad edge in their whole closure 7; with no bad edge at their own writers 37`, measured). Those 37 flat targets
whose writers have no broken input at all point away from missing inputs: for them the cause is in the pass itself (guess: a draw that writes nothing,
an emptied indirect record, a shader that outputs zero, scissor or blend), which the graph cannot see.
(The live-target columns of that table counted targets without a measure and are wrong; fixed afterwards in `flow_explain`, **not yet re-run**.)

## 5. Fixes in the code (each switchable; default = fixed; none built or run: the game run began first)

1. **Format 67 (R9G9B9E5) maps to `E5B9G9R9_UFLOAT_PACK32`** (`objects.rs vk_format_for`). Bit layout identical (red low, shared exponent high; read from the
   DXGI definition, not measured). `victory-formats` already knows 67 as 4 bytes. `TESSERA_NO_FMT67=1` restores the null slot. Removes up to 1,757 null reads; effect on the
   picture unmeasured.
2. **Two-tier texture budget** (`descriptors.rs`, `reach.rs`, `lists.rs push`, `submit.rs`, `pipelines.rs`): slots a shader's own table layout names (exact) are written first and may use the whole budget; the
   speculative slots (the +64 margin and the whole-heap pass) may charge only `TESSERA_BUDGET_SOFT_FRACTION` (default 0.5) of it; a speculative texture over that share is
   deferred, not refused, and is written when a shader names it. `TESSERA_BUDGET_TWO_TIER=0` restores the old rule. Why: in the emulation the old rule refuses
   24,274 textures while the textures named by static slots are only the number printed in the "textures named by a static slot" line (**not yet run**; the old
   run C charged 6.05 GiB of estimate against a 3 GiB budget because the whole-heap pass ran in slot order).
3. **Placed views over written resources share the resource's image** (`objects.rs placed_alias`, `alias_matches`; `descriptors.rs` placed branch). A placed texture view whose
   address, dimension, width, height, depth/array size and texel size (bytes, block) equal those of a texture resource that the GPU can write (render target or UAV flag, not depth,
   not multisampled) takes that resource's image and a view of the view's format (Vulkan format class 32-bit: R32_UINT and E5B9G9R9 are compatible; the images are made
   `MUTABLE_FORMAT`, read in `objects.rs make_image`). The budget is charged for the resource, not twice. `TESSERA_NO_PLACED_ALIAS=1` restores the separate image.
   Order matters: this only works with fix 1 (before it the slot was null). Dry check: with all three fixes the alias edges go 1,737 -> 0 and the "host image written earlier"
   edges rise by the same amount (28,198 -> 29,935); null-budget edges 4,765 -> 0; format-67 nulls 1,757 -> 0 (`<scratch>/flowF.txt`). That is the CPU graph; no picture was rendered.
   Guess: a view of a UAV-written image with a different format needs the image to be created for that use; RADV may refuse a view format outside the image's
   format class (it is the same class) or lose compression (unmeasured).
4. Not fixed, with the reason: history inputs (21 images without bytes cannot be loaded; loading the 6 that have bytes affects 12 reads);
   t254/u253 (needs the directory, research/10 section 4.3); the title's null views (correct as null).
4. Measurement fixes: `content` lines, `TESSERA_FLOW_WATCH`, `Objects::existing_image`.

## 6. Card runs (each one command line; `T`, the environment and the order are below; the dry analysis of any output file follows)

Common: `export DXIL_SPIRV_DIR=<work>/tools/dxil-spirv-new/build TESSERA_DATA_DIR=<work>/tessera-data TESSERA_TEXTURE_BUDGET_GIB=3; T=<work>/tessera-traces/20261128-172833/trace-1795876185.tess; W=0x2,0x130c,0x1355,0x1332,0x1330,0x0e,0x113c,0x13,0x11a8,0x11a6,0x1f2,0x1f3,0x1343,0x1341,0x12e0,0x1331,0x19f; cd <clones>/tessera`
Build first (game closed): `nice cargo build -j 5 --release -p tessera-replay --features tessera-replay/dxil-spirv --offline`.

Switches of the three fixes: `TESSERA_NO_FMT67=1`, `TESSERA_BUDGET_TWO_TIER=0`, `TESSERA_NO_PLACED_ALIAS=1` (default each = fixed). Fix 3 needs fix 1.

1. Baseline in this window: `TESSERA_NO_PLACED_ALIAS=1 TESSERA_NO_FMT67=1 TESSERA_BUDGET_TWO_TIER=0 TESSERA_FLOW_MEASURE=1 TESSERA_FLOW_WATCH=$W target/release/tessera-replay $T --frame1 > $TESSERA_DATA_DIR/r26-1.txt 2>&1`
2. Format 67 and alias (the HDR path), budget old: `TESSERA_BUDGET_TWO_TIER=0 TESSERA_FLOW_MEASURE=1 TESSERA_FLOW_WATCH=$W ... --frame1 > r26-2.txt`.
3. Budget only: `TESSERA_NO_PLACED_ALIAS=1 TESSERA_NO_FMT67=1 TESSERA_FLOW_MEASURE=1 TESSERA_FLOW_WATCH=$W ... --frame1 > r26-3.txt`.
4. Both fixes (defaults), output `r26-4.txt` (it rewrites `frame1/*.png`; copy the old ones first if wanted).
5. History: both fixes, all three frames: `TESSERA_FLOW_MEASURE=1 TESSERA_FLOW_WATCH=$W target/release/tessera-replay $T > $TESSERA_DATA_DIR/r26-5.txt 2>&1` (no `--frame1`).

What to read (`grep '^content' file`): the lines `at=submissionN` show, for each watched image, after which submission it stops being flat; `at=present1` lists all targets.
- `0x1332` going from 57 distinct values (run 1) to many: the alias/format-67 fix (run 2) or the budget (run 3) was starving the HDR compute. Also read `0x1330`, `0x1355`. `diff=` for `0x1332`, `0x1355`, `0x2` is the number to compare.
- `0x130c` (UI) moving from flat: the budget fix. In run 3 and 4 the 5 UI draws with null textures get them.
- Run 5: if `0x2` or `0x1355` is non-flat at `at=present2` or `present3` while flat at `present1`, the cause is history the first frame cannot have. If it is flat at all three, history of frame 1 is not the explanation and the pass-level cause is next (the 37 flat targets with clean inputs).
- Redo the graph on the CPU from any of these files: `TESSERA_DRY=1 TESSERA_DRY_FLOW=1 TESSERA_DRY_FLOW_AT=present1 TESSERA_DRY_FLOW_CONTENT=$TESSERA_DATA_DIR/r26-4.txt tessera-replay $T` (add `TESSERA_DRY_FRAMES=1`).

What would prove each fix wrong: alias+format 67 (run 2): the same `distinct`/`diff` for `0x1332` as run 1, or a validation error / device loss when the view is made (the view format over an R32_UINT image is the unmeasured part); budget: runs 3 and 4 leave `0x130c` flat and the refused count in the run's own "textures reached by draws" line unchanged (then the emulation's reading of the budget is wrong); history: run 5 flat in all frames.

## 7. Not done / open

- After the game run ended: `cargo build --release`, `cargo clippy -p tessera-render -p tessera-replay --all-targets --no-deps -- -D warnings` (clean), the two pure tests `reach::tests::window_is_cut_at_the_heap` and `reach_merges_and_reports_only_new_slots` (pass), `sh tools/policy-check.sh` (clean), and the dry flow with the fixes (`flowF.txt`; 68 s, exit 0). No GPU work; none of the fixes was run on the card.
- Emulated budget with the two-tier rule (3 GiB): 0 textures refused, 1.51 GiB charged; the 478 textures named by static slots need 0.80 GiB (all measured by the dry tool; the old rule refused 24,620 in the same tool, equal to the real run's 24,620 after the emulation was corrected to count the soft share). The tool's old reading (24,274) came from the first emulation before the exact-slot bookkeeping.
- The 37 flat targets with clean inputs need a pass-level look (what the draw wrote; scissor, blend, depth test): not in this tool.
- Wide-heap draws (7,831 edges, 63 recordings listed by `wide-heap nodes ...`) read through indices the graph cannot enumerate. They include most of exec 12 (G-buffer fill), 15 (shadow maps), 19 (material compute) and 22 (lighting).

## 8. Card runs 1 to 4 (2026-11-29, about 02:10 to 02:20)

Run by Claude, one at a time, kernel log checked after each (0 lines each time). Outputs in
`<work>/tessera-data/r26-{1,2,3,4}.txt`. Each run: exit 0, about 123 s wall.

| Run | Fixes on | `0x1332` (lit HDR) distinct / diff | Final `0x2`, `0x1355`, UI `0x130c` | Textures refused | GPU total (ms) |
|---|---|---|---|---:|---:|
| 1 | none | 57 / 0.00039 | flat | 24,620 | 67.6 |
| 2 | format 67 + placed alias | 7,907 / 0.46693 | flat | 24,620 | 64.8 |
| 3 | two-tier budget | 56 / 0.00055 | flat | 0 | 64.8 |
| 4 | all three | 8,115 / 0.46612 | flat | 0 | 65.4 |

- The format-67 and placed-alias fix is what fills the lit image; the budget fix does not. No validation
  error or device loss came from the view format over the R32_UINT image.
- The budget fix removes the refusals (1.51 GiB charged of 3) and does not move the UI image: by section 6's own
  criterion the budget was not what kept `0x130c` flat.
- The final image, the 10-bit image before it and the UI image stay flat in all four. The break is after the
  lighting stage.
- Seen by Claude in `frame1/color-001332-...png` of run 4: a figure in a hat on a porch in silhouette, hills and
  trees in blue behind, sky clipped to white, the whole foreground black.

Run 5 (history, all three frames) was not run.

## 9. Card runs 6 and 7: the render-target parser fix (2026-11-29, about 11:16 to 11:23)

Run by Claude, one at a time, kernel log 0 lines after each, exit 0 both. Same command as run 4 with the watch list of
section 6. Run 6 is the default (commit `681b563`: eight formats then the count); run 7 is the control in the same
window with `TESSERA_RT_COUNT_FIRST=1`. Outputs `r26-6.txt` and `r26-7.txt`; run 6's pictures are kept in `frame1-r6/`.
One run each.

| | Run 7 (count first) | Run 6 (formats first) |
|---|---|---|
| Flat targets at the last content line, of 117 | 83 | 53 |
| Final `0x2` | flat | diff 0.24975, 2 distinct values: (0,0,0,0) and (1,1,1,0) |
| UI `0x130c` | flat | flat |
| Composite `0x1355` | flat (000000ff) | flat |
| GPU total (ms) | 64.0 | 66.3 |

- The fix is a real one: 30 targets that were flat have content (list: `tessera-data/r26-6-newly-filled.txt`), no
  validation error, no device loss.
- By the criterion written before the run, it is NOT what keeps the UI image flat: `0x130c` is still one value with
  the write masks on. The 26 blended UI draws (SRC_ALPHA / INV_SRC_ALPHA) now may write and leave nothing.
- The final image is written now, with near-black values on a quarter of its pixels; both its image inputs are flat.
- Guess, not measured: the UI draws' source alpha is 0 because the textures they sample are null or empty (they read
  through indices the flow graph does not enumerate), so the blend leaves the target as cleared.

## 10. Card run 8: vertex input (2026-11-29, about 11:45)

Run by Claude on the user's word, kernel log 0 lines after, exit 0, no validation or device error. Same command as
run 6 with commit `61b61ce` (a declared input layout becomes Vulkan vertex attributes). Output `r26-8.txt`, pictures
kept in `frame1-r8/`. One run; the control is run 6 of the same morning (same command, the commit before).

| | Run 6 | Run 8 |
|---|---|---|
| Flat targets, of 117 | 53 | 43 |
| Final `0x2` | 2 distinct values | diff 0.90314, 112,571 distinct |
| UI `0x130c` | flat | diff 0.00679, 1,211 distinct |
| Composite `0x1355` | flat | diff 0.87689, 36,133 distinct |
| GPU total (ms) | 66.3 | 66.2 |

- Cause of the flat UI image and the flat composite, measured: 67 draws of frame 1 (29 pipelines) use vertex shaders
  that read stage inputs, and the replay gave every pipeline an empty vertex input state. The 26 blended UI draws
  sample no texture (read in their SPIR-V), so textures were never their problem.
- Seen by Claude in the pictures. UI image: three status bars with icons at the top left and two money counters at
  the top right, clean. Final image: the sky with clouds, a tree line, a distant airship and the figure in a cap in
  silhouette are right in the upper right part; the HUD bars are composited at the top left; the rest (the lower half
  and the left 40 %) is clipped to white, with a red and blue fringe at the edge of the white. The top right HUD
  counters are lost in the white.
- Open: the white area. Guess, not measured: exposure or bloom (`0x1f3` 1x1 RGBA32F is read before its first write;
  `0x1b1` has no bytes; history inputs of section 4), which a first frame cannot have. Run 5 (all three frames) is the
  test of that: if the white shrinks at `present2` and `present3`, it is history.
