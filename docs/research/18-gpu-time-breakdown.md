# 18. Where the 65 ms of GPU time go (2026-11-28)

Labels: **measured** (command or file named), **read-in-code** (file), **derived** (arithmetic on measured numbers, shown), **guess**.
Nothing in this round touched the GPU. The new switches have not been run. Dry output used: `tessera-data/dry-shapes-18.txt`
(command: `TESSERA_DRY=1 TESSERA_DRY_SHAPES=all TESSERA_DRY_FRAMES=1 target/release/tessera-replay <run-3 trace>`, exit 0, 59 s).

## 1. New tools

| Switch | What it does | Where |
|---|---|---|
| `TESSERA_GPU_BREAKDOWN=<tag>` (any value but `0`) | A timestamp pair around every render pass, every compute stretch between two barriers, every clamp batch, copy, clear and memory fill. Table sorted by time (`TESSERA_GPU_BREAKDOWN_TOP`, default 60), totals by class, by target size, by submission; every segment to `$TESSERA_DATA_DIR/breakdown-<tag>.tsv`. | `breakdown.rs`, `lists.rs seg_open/seg_close` |
| `TESSERA_SKIP_SUBMISSION=n,m` | Submissions n, m (1-based, trace order) submit only their start and end stamps. Translation, descriptors, uploads and binds still run. | `submit.rs execute` |
| `TESSERA_SKIP_COMPUTE=1` | No direct or indirect dispatch is issued (same as `TESSERA_SKIP_PASS_KIND=compute`). The clamp still runs. | `lists.rs skip_reason` |
| `TESSERA_SKIP_PASS_KIND=a,b` | `compute graphics mesh vertex copy clear write size:WxH` (size = first bound attachment). The clamp cannot be skipped on purpose: a draw reading unclamped arguments is the device-loss hazard of research/12. A typo exits 2 before GPU work. | `breakdown.rs Switches` |
| `TESSERA_REPEAT_FRAME=k` (+ `TESSERA_REPEAT_ONLY=n,m`) | After a submission has run and been read, its command buffers run again k times, one fence each, then once more as k runs in one queue submission. Prints first / single / chained per submission. | `submit.rs repeat_submission` |
| `TESSERA_DRY_SHAPES=all` (dry run only) | Per execute of frame 1: calls by pipeline kind and target set, units, viewports, barrier/clear/copy counts. | `dry.rs print_shapes` |

Breakdown caveats (read-in-code): each stamp is preceded by a global ALL_COMMANDS barrier, so segments run one after another; the mode removes any overlap the
title's barriers left and adds 2 barriers per segment (counted as "breakdown barriers added"). Its whole-submission total is higher than an ordinary run; the
per-class numbers are what to read. "Outside segments" = whole span minus the segments = the title's own barriers, state changes, and whatever the stamps' barriers
did not attribute. Texture uploads are NOT inside the timed span (`uploader.flush` is a separate one-shot submission, `submit.rs` before the timed submit); their wall
time is already printed in the "textures:" line. The only replay-own GPU work inside the span is the clamp (class `clamp`) and its barriers.

Why `TESSERA_REPEAT_FRAME` repeats submissions and not the whole frame (read-in-code): (1) `ClampKit::begin_submission` resets the entry table cursor, so the next
submission overwrites the entries an earlier submission's command buffer reads; (2) descriptor buffers and title memory are rewritten between `Execute`s and the command
buffers do not carry copies; (3) `ReleaseObject` destroys images between submissions, so an earlier submission's command buffers would name destroyed objects. A
whole-frame replay after the fact would be undefined behaviour on the card. Nearest sound equivalent: repeat each submission directly after it ran, when nothing has
changed (it reads its own outputs as inputs, which can change the work a little; the clamp budget words are cleared before each single run, not between the runs of the chained
one, `chain_budget_emptied` says if that mattered). Command buffers are begun with SIMULTANEOUS_USE in this mode (needed to resubmit); whether RADV costs that anything is unmeasured.

## 2. What the heavy submissions are (dry walk, frame 1)

Numbers are CPU-known counts from the trace; GPU-written indirect arguments are unknown here (counted in records). "units" for `ExecuteIndirect` are records.

**Submission 19** (26 recordings, 186 barrier calls, 16 `OMSetRenderTargets`, 10 clears, 6 copies): compute 791 calls over 462 distinct pipelines: 128 direct `Dispatch`
(737,955 groups, largest 115,200) and 663 `ExecuteIndirect` type 2 (one record each, each a different shader for the most part). Graphics about 300 calls:
2560x1440 `RGBA16F + R32_UINT` with `D32_S8`: 180 indirect type-0 draws on 180 distinct pipelines; 2560x1440 `RGBA16F` + depth: 12 indexed direct, 16 indirect;
2560x1440 depth-only: 67 calls on 65 pipelines; small passes at 1024x1024, 256x256, 512x512, 1280x720; 3 draws with no render target (the replay drops these). Reading
(guess): a screen-sized material or shading stage driven by per-shader indirect dispatches.

**Submission 22** (32 recordings, 97 barriers, 17 target sets, 10 clears): compute 389 calls on 349 pipelines: 89 direct (688,197 groups, largest 57,600 = 2560x1440/64) and
300 indirect type 2. Graphics: 2560x1440 `RGBA16F`+`D32_S8`: 94 mesh+PS calls (90 direct `DispatchMesh`, 154 groups), 70 vertex+PS calls (62 indirect); 2560x1440
`R32F,R8,R8`: 39 mesh+PS and 31 vertex+PS; many full-screen triangles (`DrawInstanced` of 3 vertices) at 1280x720, 640x360, 320x180, 160x90 (a downsample chain).

**Submission 11** (1 recording, 50 barriers, 3 writes): compute only, 358 calls on 26 pipelines: 79 direct dispatches (64,010 groups, largest 16,384) and 279 type-105 indirect
(one record each). No target.

**Submission 12** (32 recordings, 56 barriers, 8 clears, 14 `OMSetRenderTargets`): the main geometry. 2560x1440 mesh+PS into 6 colour targets
(`RGBA8_SRGB, RGBA8, RGBA8, RGBA8, RG16F, RGBA8`) + `D32_S8`: 1,527 calls on 97 pipelines (91 direct `DispatchMesh`, 1,436 indirect type 10); 2560x1440 mesh+PS into 3 targets
(`RGBA8_SRGB, RGBA8, RG16F`)+depth: 495 indirect; 130 indirect indexed draws (vertex+PS) on 2 pipelines. Compute 103 calls (62 direct, 29,455 groups, 41 indirect). The 6-target + depth
pass is a G-buffer fill.

**Submission 15** (32 recordings, 70 barriers, 32 `OMSetRenderTargets`, 5 clears): shadow maps. Depth-only `D16` targets: a 1024x4096 atlas with 1,024x1,024 viewports (mesh-only 1,187 calls on 73
pipelines, mesh+PS 589, vertex 178), 2048x2048 (82 mesh + 22 vertex draws, 108,660 vertices), 512x512, 256x256, plus a 64x64 `R32F`+depth (219 mesh). Compute 103 calls (61 direct,
8,298 groups).

Across the frame: 925 title barrier calls (research/10 and the dry file agree), 23 submissions, indirect records 6,693.

### Things that look like the replay doing more than the title asked (checked against the code)

- Dispatch conversion from threads: only `DispatchX` flag 0x20 is converted, 64 calls in submission 10 (342,636 threads in all, largest 59,427). Not a heavy source. Read-in-code: `lists.rs dispatch_x`.
- Viewport defaulting to the full target: the dry walk finds a title viewport set for every graphics call counted above (viewports column), and the replay re-applies the title's last viewport and scissor at each pass (`lists.rs ensure_rendering`). The render area is the full target (`ensure_rendering`), so a pass whose viewport is a tile (submission 15: 1024x1024 in 1024x4096) has a full-size render area but a tile-size scissor. Cost of the area: unmeasured, guess small.
- Attachments: every pass declares 8 colour attachments, slots without a view are UNDEFINED/DONT_CARE (`ensure_rendering`). Bound ones are `LOAD`/`STORE` with the GENERAL layout every pass (read-in-code), so each pass reads and writes the whole target. The title's own loads and stores are not in the trace: the replay cannot know which targets were cleared or discarded.
- Per-draw pass begin/end: not present. 167 passes for 9,386 commands (measured, research/14 section 6).
- Sample count: no multisampled target in frame 1 (dry run: "multisampled image" tally absent; every shape key above has no samples suffix).

## 3. Suspects, ranked

Ranking is by the size my evidence supports, not by certainty. Every item names what would prove it wrong.

**S1. The replay empties indirect commands, so it does LESS work than the title (a correctness bug that also biases the time low).** Measured: `tessera-data/t1.txt`, `t2.txt`, `t3.txt`
print `indirect GPU clamp: ... N emptied for the budget` for four submissions: 160 / 159 / 161, 371 / 379 / 359, 241 / 239 / 238, 83 / 82 / 83 emptied, while the same lines show only 0.24 to 11.7 M
work units charged against a limit of 2^29 = 536,870,912 (read-in-code, `indirect.rs BUDGET_DEFAULT_LOG2`). So the limit was not reached. Read-in-code: `shaders/indirect_clamp.comp` charges with a compare-and-swap loop that gives up after 64 tries and then empties the
record as "emptied for the budget"; many of the 64 invocations of a group and many groups contend on one word. The counts differ by run (159 to 161, 359 to 379), which a deterministic budget would not do. Mechanism: **guess**. That
about 855 of 6,693 indirect commands (13 %) run empty per frame is measured (sum of the first run's four lines). Would prove it wrong: run 6 below (limit 2^31) leaving the numbers unchanged confirms the limit is not the
cause; a deterministic count that matches a work total would refute the contention guess. Impact: the 65 ms excludes the work of those commands, and the picture lacks their draws and dispatches. A fix (an `atomicAdd`
charge, or retry without a cap) needs the SPIR-V in `indirect_spirv.rs` regenerated with glslang; not done, it changes defaults.

**S2. 3,478 of the 4,623 barriers are the replay's own clamp barriers; each also ends the render pass and drains the whole GPU.** Derived: title barriers 925 (dry file) + clears 63 x 2 + copies 47 x 2 = 1,145; 4,623 - 1,145 = 3,478 = 2 x 1,739, the measured clamp dispatch count
(research/14 section 6: "1,739 clamp dispatches", "4,623 barriers"). The match is exact, which supports that every batch has one dispatch. Each is a global ALL_COMMANDS to ALL_COMMANDS barrier with memory write to read/write
(read-in-code `lists.rs hoist`, `barrier_all`) that waits for everything in flight, and the frame is made of short passes between them. Time per barrier on this card: unmeasured. Run 1 prints the clamp class total and "outside segments".
Would prove it wrong: clamp class plus outside-segments small (a few ms) in run 1. Cheap lower bound: none without a code change; `TESSERA_CLAMP_BATCH=0` raises the barrier count, so it is not a test.

**S3. Texture views cost about 20 ms (measured) and the part that is the replay's doing is unknown.** Measured: 64.3 to 69.9 ms with views, 44.9 ms with `TESSERA_NO_TEXTURE_VIEWS=1` (research/14 section 6; one run of the second). What it contains: real texture reads
(the title does these too) versus null descriptors in the "off" run returning at once (a shader that samples nothing is cheaper than any sampled one, so the difference is not the replay's overhead). Replay-own candidates, all unmeasured: (a) every image is created with `MUTABLE_FORMAT` and no format list
(read-in-code, `objects.rs` near line 532) and storage usage when the title asks for UAV (flag 4); **guess**: RADV may then keep compression (DCC) off for such images, which raises bandwidth for the G-buffer and the 2560x1440 targets; not looked up in Mesa. (b) 24,620 textures refused over the
budget read as null (research/14 section 6): fewer reads, not more. (c) Samplers: the trace has none, the default is linear/repeat (research/10); the title may use anisotropy the replay does not (cheaper here, not dearer). Run 3 (breakdown with views off) splits the 20 ms by pass.

**S4. Cold start of each submission.** Each submission is timed alone after the replay spent 8 to 15 ms of CPU (seconds before the first), with the card idle between (research/14). Clocks, caches and the first use of each pipeline can be in the figure. Unmeasured. Run 2 compares first run, warm single runs and a chained run per submission; if warm is much lower the 65 ms overstates a running game.

**S5. Pass-level overhead of LOAD/STORE on every target in each pass.** Read-in-code: each pass loads and stores all bound attachments; with a 6-target + `D32_S8` G-buffer at 2560x1440 that is about 107 MB read and 107 MB written per pass at 4 B/texel colour and 5 B depth (**derived** from the formats above, uncompressed worst case). 167 passes, most small. Only the 2560x1440 passes matter; run 1 shows their count and time. Would prove it wrong: few graphics passes at 2560x1440 or their total below a few ms.

**S6. Indirect execution as such.** Submission 12 has 1,436+495 indirect mesh records and submission 19 has 663 indirect dispatches on separate pipelines; each is a pipeline bind plus an indirect dispatch whose arguments are mostly small or zero (guess). The console runs the same count. Not the replay's doing unless S2. Run 4 (compute skipped) and run 5 (graphics skipped) split by kind.

Not suspects by evidence: dispatch conversion (section 2), sparse-mirror reads in hot loops (the mirror binds lazily at translation time, 8 ms for a burst; no per-draw mirror work at GPU time), default viewport, per-draw pass splitting.

## 4. Card runs (at most 6, in order)

All with `export DXIL_SPIRV_DIR=<work>/tools/dxil-spirv-new/build TESSERA_DATA_DIR=<work>/tessera-data TESSERA_TEXTURE_BUDGET_GIB=3`, `T=<work>/tessera-traces/20261128-172833/trace-1795876185.tess`, `cd <clones>/tessera`. One run at a time, game not running, kernel log checked after each.

1. `TESSERA_GPU_BREAKDOWN=a target/release/tessera-replay $T --frame1 > $TESSERA_DATA_DIR/bd-a.txt 2>&1`
   Reads: the slowest 60 segments, class totals (graphics, compute, clamp, copy, clear, write), by target size, by submission with "outside segments". Clamp plus outside segments large (S2) vs graphics at 2560x1440 large (S5) vs compute large. Also the first card use of the new stamps: if "segments with a stamp not read" is above 0, the table is incomplete.
2. `TESSERA_REPEAT_FRAME=3 TESSERA_REPEAT_ONLY=11,12,15,19,22 target/release/tessera-replay $T --frame1 > $TESSERA_DATA_DIR/rep-a.txt 2>&1`
   Per submission: first, three single runs, chained per run. Warm well below first: cold-start effects (S4). Warm equal to first: the replay's work is the cost. Chained below single: the CPU gap and idle clock matter. A device loss here is a new finding (resubmission is new code).
3. `TESSERA_GPU_BREAKDOWN=notex TESSERA_NO_TEXTURE_VIEWS=1 target/release/tessera-replay $T --frame1 > $TESSERA_DATA_DIR/bd-notex.txt 2>&1`
   Compare per segment with `breakdown-a.tsv` and `breakdown-notex.tsv`: which passes carry the 20 ms (S3).
4. `TESSERA_SKIP_COMPUTE=1 target/release/tessera-replay $T --frame1 > $TESSERA_DATA_DIR/skipc.txt 2>&1`
   `gpu busy` drop = compute's share (clamp stays). Later passes read stale argument data, so treat as a bound.
5. `TESSERA_SKIP_PASS_KIND=graphics target/release/tessera-replay $T --frame1 > $TESSERA_DATA_DIR/skipg.txt 2>&1`
   `gpu busy` is graphics-free time: compute + clamp + barriers. If runs 4 + 5 each leave a large remainder, that remainder is clamp and barriers (S2).
6. `TESSERA_INDIRECT_BUDGET_LOG2=31 target/release/tessera-replay $T --frame1 > $TESSERA_DATA_DIR/budget31.txt 2>&1`
   "emptied for the budget" unchanged (about 160, 370, 240, 83): the cap is not the cause and S1 stands (contention in the charge loop, guess). Zero: the 2^29 limit was being hit after all, and the work-unit totals printed are wrong.

## 5. Static check status

Dry run with the new code: exit 0 (`dry-shapes-18.txt`). Build and `clippy -D warnings` (`-p tessera-render -p tessera-replay --all-targets --no-deps`) were clean before the last edit (the tsv file name uses the breakdown tag);
the pure test `breakdown::tests::switches_parse` passed. The last edit was not rebuilt or re-linted: a game run started while it ran and the heavy commands were stopped. `sh tools/policy-check.sh` clean before that edit.

## 6. First card run of the breakdown (coordinator, 2026-11-28 about 19:45)

`TESSERA_GPU_BREAKDOWN=a TESSERA_TEXTURE_BUDGET_GIB=3 tessera-replay <run-3 trace> --frame1`, output
`tessera-data/bd-a.txt`, table `tessera-data/breakdown-a.tsv`. Exit 0, no amdgpu fault line. One run.

| Class | Segments | ms |
|---|---|---|
| compute | 2,238 | 46.2 |
| graphics | 167 | 12.2 |
| clamp (the replay's own) | 1,739 | 7.4 |
| clear | 63 | 1.0 |
| copy | 47 | 0.5 |
| all segments | 4,254 | 67.3 (whole-span sum in this mode 73.6; 64 to 70 without the mode) |

- Graphics passes on 2560x1440 targets: 7.7 ms in 65 passes; 1024x4096 shadow atlas 2.6 ms; 3840x2160: 0.02 ms.
- Compute, split from the table: direct dispatches of 3,600 groups or more (candidates for screen-sized work:
  57,600 = 320x180 groups of 8x8 on 2560x1440; 14,400; 28,800; 115,200) 20.8 ms in 96 segments; small direct
  dispatches 7.3 ms in 476; group count unknown on the CPU (indirect, thread counts) 18.2 ms in 1,666.
- The ten slowest compute segments sum to 18.4 ms; one alone (submission 19, two dispatches, 28,800 groups)
  takes 8.7 ms.
- By submission, compute: 19: 20.9 ms; 22: 7.9; 11: 6.2.

Not established: whether these compute shaders run as the title intends (24,620 texture slots are null over the
budget; the reserved address buffers t254/u253 are zero; about 13 % of indirect commands are emptied by the
clamp), so their cost may be higher or lower than on the console.
