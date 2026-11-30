# State of work (handover)

Updated 2026-11-29 late, after the presentation rows of the 2D audit (a second batch on top of the morning's
nine fixes). This is the first file to read when work resumes. Keep it current: rewrite the "Now" section
whenever the state changes, before stopping for any reason.

Progress by milestone, item by item, is in `docs/PROGRESS.md`; update it when an item changes state.

## Standing agreements with the user (binding)

- **Success is 30 frames a second in play.** Not 60.
- **Priority, set 2026-11-28 evening:** remove the CPU / memory bottleneck first. Picture correctness is second
  and can borrow from community forks later. The user considers 30 fps at 720p a success even without
  lighting or textures.
- Linux only.
- In this repository Claude commits itself (no push, no Co-Authored-By line, subjects `Area: what is now
  true`) and works as orchestrator of agents. Agents do not commit. Their work is verified before each commit.
- **Game runs only on the user's word**. Claude launches, the user plays, Claude ends the run. Runs are
  short (about 3 to 4 minutes). The user is fine with blind runs (white window). No builds or heavy work while
  the game runs: tell running agents to pause, and tell them when it ends.
- **GPU safety (after the incident below):** a program that can hang the card is never run in a loop, one run
  at a time, and `journalctl -k -b --no-pager | grep -cE 'amdgpu.*(page fault|timeout|reset)'` is checked after
  each run (it must print 0). GPU tests require the same approval as a game run.
- Every claim is measured, sourced or an explicit guess. If the user's observation contradicts a measurement,
  the observation wins.
- **Every game run uses a local copy of the save data** (2026-11-29). Both launchers default to
  `data-tessera-save`. An empty data folder would prevent checkpoint comparisons.
- **Blind runs have an uncontrolled starting scene.** The white window prevents the player from
  confirming where a run starts. Compare runs only when draws and dispatches per frame match and report
  those counts beside every rate, and do not attribute a rate difference between two blind runs to a switch
  without a repeat. Measured example: runs A and `storethread1` had the same settings and gave 14.4 and 11.8
  presents/s.
- **Other forks are for reading, not running** (user, 2026-11-29): clones such as `VIctory-xmem`, `coasting` and
  `victory-linux-nvidia` beside this repository are there so their code can move tessera forward. Do not build,
  run or adopt one unless the user says the community has settled on it.
- After every game run give the fixed run summary: `sh tools/run-summary.sh <log>`.
- The user wants MangoHud on the game window (it works, see below).

## GPU incident, 2026-11-28 17:32

Repeated faulting replays caused 15 amdgpu ring resets. Hyprland aborted and the desktop required a restart. Run GPU tests one at a time and check the kernel log after each test.

## Current status, 2026-11-30

A live run launches the game. A card run replays a recorded workload on the GPU. The default live renderer copies title memory. The opt-in shared pool ran in livepool1, where the gameplay scene drew black. The default copy path drew partial gameplay at about five presents per second at matched draw counts with 1080p output (live36, one sample).

**RESUME HERE (2026-11-30 about 11:45, CHECKPOINT; newest, supersedes the points below).**
- **Decided:** M3 gate, continue (the user). D15: standard output is the title's 1080p mode; the live launcher sets
  `VICTORY_OUTPUT=1920x1080` by default (`bb2d0ec`). Councils research/55 (tessera) and research/56 (xmem,
  linux-nvidia): copy-stage tuning frozen; fork numbers are not planning numbers.
- **Measured today:** the title renders at 2560x1440 at its default size; frame 1 replay GPU 72-74 ms warm = cold (r33);
  live at the saved checkpoint with 1080p output: GPU 45 → 32 ms, wall 238 → 197 ms at matched draws (live36 vs live35). Lux factor and
  CPU-only slot skipping ruled out (research/54). This GPU is an RX 6800 (16 GB).
- **Next (agreed order):** the pool path's black world: W5a (release at the fence in shared mode) plus the copy stage's
  false change on every epoch; gate: a pool run at matched draws, picture not black, copy < 30 ms. Then F2 (release at
  Execute) on the pool path. The proposal uses switches and CPU tests, followed by one approved pool run. Work had yet to start.
- **Open for the user:** the launcher still does not set the five keep-on switches (housekeeping, not approved yet);
  the vendored `resolution.rs` compares short title code-byte patterns (policy question); flashing every frame in
  live36 (cause unknown).
- **Committed and awaiting a run:** `TESSERA_PIPELINE_SLOW` (`11c772c`) and the translator stack guard (`438d918`, which changes the translator fingerprint so the next run re-translates). Slot census, lux-slot and dry-flow tools remain unmerged.
- **Parked (2026-11-30 afternoon): research/57**, a council on the serial frame chain. Raw console descriptors
  rejected as stated (the heap holds our own tokens); heap write hooks worth about 4-6 ms. Survivors for later:
  descriptors built once per view, staging only reachable bytes for `root_srv`, preparing state at list Close.
  Not in the agreed order; the user will bring it back when relevant.


**G0, part (b): live36 (2026-11-30 11:29-11:32, approved by the user; `VICTORY_OUTPUT=1920x1080`, otherwise live35's
switches without the tee and live35's builds; log `poc/runlive36-tessera-112917.log`; kernel count 0 before and after;
ended at the 1600-present cap by `wineserver -k`, exit 137).** Matched against live35 at the same spot (presents
1261-1441, 7,963-8,001 draws and 1,992-1,998 dispatches against 7,965-8,021 and 1,993-2,010), ms a present from the
`tessera-cost:` lines (measured, one run each):

| | wall | copy | desc | record | fence | gpu |
|---|---|---|---|---|---|---|
| live35 (default output, 2560x1440 render) | 237.0-244.8 | 107.5-110.3 | 44.0-45.0 | 27.5-27.8 | 33.7-35.3 | 44.4-45.9 |
| live36 (1080p output, 1280x720 render, guess from the title's 2/3 scale) | 196.3-198.4 | 89.7-90.7 | 42.5-43.2 | 26.1 | 23.1-24.1 | 32.1-32.2 |

- **GPU -28 %** (45 to 32 ms): past the 25 % falsifier, so resolution is a lever, but a quarter of the pixels removed
  only about a quarter of the GPU time. Most of the GPU cost does not scale with pixels (guess: per-draw and compute
  work). 32.2 ms sits at the 33 ms budget with no margin.
- **Wall -40 ms** (238 to 197): copy -18, fence -11, gpu -13; descriptors and record unchanged.
- Retracted: during the run I read the HUD's 20.6 GPU ms at present 1215 as "about 55 % less". That was one
  instantaneous reading at unmatched counts (7,166 draws, 1,224 dispatches); the matched figure is -28 %.
- The user saw the picture flashing every frame (their observation; cause not checked). Ground shaded purple-pink in
  the user's screenshot, not black (one screenshot, not checked against live35 pictures).
- Shutdown printed `FATAL: exception not rethrown` / `Exception frame is not in stack limits` (2 lines); guess: from
  the `wineserver -k`; not checked against earlier runs' endings.

**G0, part (a) done (2026-11-30 about 11:40, card run r33, approved by the user; kernel count 0 before and after).**
- Render size (dry replay of frame 1, `TESSERA_DRY_SHAPES=all`, `tessera-data/g0-dry-shapes.txt`; measured): the scene
  renders at **2560x1440** (33 draw classes); only 2 classes target 3840x2160 (final upscale/UI, guess). So every
  GPU figure so far (replay 66-74 ms, live 45.5 ms) was at 2560x1440 render.
- Warm repeat (`TESSERA_REPEAT_FRAME=3 tessera-replay --frame1`, class S, build `4ac80ec`,
  `tessera-data/r33-g0-repeat3.txt`; measured, one run): first 73.9 ms, best single repeat 72.3 ms, chained 79.6 ms a run.
  **Warm is the same as cold**: the cost is not first-use (pipelines, caches). Submission 19 (the heavy compute one) grows
  on each repeat (24.8 → 25.8, 27.3, 29.4; chained 33.7), as frame 3 did in r27 (its own outputs as inputs; guess).
  Five submissions hold 59 of the 74 ms: 19 (24.8), 12 (11.0), 22 (9.3), 11 (7.5), 15 (6.5).
- r27 gave 66.0 ms for the same frame on build `9fac4c3`; this build gives 73.9. One sample each, builds differ.
- Caveats unchanged: t254/u253 are zero; class V gave 52.8 (r28). **Reading:** at the title's own 2560x1440 render the
  replayed GPU cost is about 2.2x the 33 ms budget in class S, 1.6x in class V.
- **Part (b) needs the user:** a lower render size cannot be replayed from this trace (it was recorded at 1440p); it needs
  a live run with `VICTORY_OUTPUT=1920x1080` (render 1280x720, a quarter of the pixels) or `VICTORY_RENDER_SCALE`.

**Council 2026-11-30 (research/55):** both sides: unproven for 30 fps. Agreed: freeze copy-stage tuning; G0 (the
title's GPU cost, warm repeat) first; then the pool's black world (W5a, epoch false-change); then F2 on the pool path.
The launcher does not set the keep-on switches. The 11:45 checkpoint above records the decision to continue the project.
Fork councils (research/56): xmem and linux-nvidia are low as evidence for 30 fps here, medium as reference. G0 = read
render-target sizes, warm replay GPU ms, then a second render scale via the vendored `VICTORY_RENDER_SCALE`/`VICTORY_OUTPUT`.
This machine's GPU is an RX 6800 (Navi 21, 16 GB), measured.

**Added 2026-11-30 (Whiplash scouts, research/54; read-only, nothing run).** Candidates, none measured here:
- CPU: a census of the copy stage's ~14,400 slots by the title's declared `XMemVirtualAlloc` access
  (GPU-read-only / write-combined), after Whiplash-NVIDIA `gpu_ro.rs`; needs protection bits in `Reserve`.
  Before any B2-style port (`gpu_owned.rs`), count CPU-changed against GPU-written slot overlap.
- Black ground: the lux factor as a restaging victim is REFUTED for live35 1540-1542 (research/54; the slot is
  never restaged and the readers see the lit frame's value). A NaN meter after `nanmeter.rs` remains a candidate.
- Pipelines: a slow-build tier (builds over 1 s capped to a quarter of the workers), and the translator stack
  guard (`depth.rs`, `TooDeep`) as a vendor port.

**RESUME HERE (2026-11-30 about 00:00, newest; supersedes the 21:10 point below). The order of work is `docs/plan-2026-11-30.md`.** Eleven read-only agents scouted
the forks and reviewed tessera. Everything is in research/52 (forks) and research/53 (tessera: architecture, GPU time,
pacing, pool, exposure, picture method). VIctory-xmem is at `0989c16` and has no release, so tessera continues. In order:
1. **Black lit surfaces, strongest lead (guess, two parts, research/52 §5).** The 257 indirect rectangle draws dropped
   per present (`indirect_topology_17`) are the title's tiled lighting. The material depth twin is missing: a depth
   image gets no STORAGE (`objects.rs:584`), so the EQUAL depth test fails. The fixes are upstream `98c654b`,
   `13bbd6f` and `8ff7913` (right-angle rule; `primitive.rs:133` is wrong). The first two are in
   an earlier private VIctory tree. Guess: an unlit world gives the luminance floor, so the exposure faults
   are a consequence (research/53 §3).
2. **Letters:** format 65 (A8) maps to R8 with no swizzle (`objects.rs:88`): a one-line fix plus a unit test.
3. **Speed:** the title waits on the renderer the whole frame (research/53 §6: Execute 274.9 + Signal 57.6 of 337.6
   ms), and the steps are serial. Next, cheapest first:
   - one run with `TESSERA_DESC_ENSURE_DEDUP=1`;
   - print `gpu_ms` on the cost line;
   - a ring of fences in place of wait-per-submit;
   - class V live (`TESSERA_LIVE_CLASS_V=1`; replay 52.8 against 64-70 ms, research/53 §2).
4. **Pool black world** is not the live25 pattern: it is dark on both buffers, with black runs in the intro
   (research/53 §7). Lead: the title is released at submit with no snapshot of pool pages.
5. **Exposure:** the alternating 16-byte buffers are GPU-only dispatch UAVs sharing a 64 KiB slot that whole-slot
   restaging overwrites (dry replay, research/53 §8). `TESSERA_LIVE_EXPO` is planned (§4) but not built.
6. **The target architecture and a six-step migration** are in research/53 §1. The verdict: as built, the renderer
   cannot reach 30 fps.

Nothing was built and no game ran; the only run was the dry replay. Retracted tonight: descriptor-store marks as the
top item (`desc_heap` is 3.3 ms now, not 169).

**RESUME HERE (2026-11-30 about 01:35, newest; the 01:20 point below still holds).** Merged after it:
- `2c9e8f2` pipeline warm;
- `ce14f07` HUD v2 (present number, run name, drop reasons, switches/twin/ring/skip rows, integer scale);
- `8f6b5e8` live tee (`TESSERA_LIVE_TEE`).

**live35** (built from `8f6b5e8`; log `poc/runlive35-tessera-012831.log`; kernel 13).
- Switches: dedup, `TESSERA_STAGE_THREADS=4`, `TESSERA_FENCE_RING=2 TESSERA_SIGNAL_SETTLE=0`, `TESSERA_PIPELINE_WARM=1`, tee at presents 1540-1542.
- **Settled 1261-1381 (7,965-7,974 draws) against live34 (8,065-8,145):**
  - wall 237.0-238.2 against 255.4-265.0;
  - fence 33.7-34.9 against 51-52;
  - copy, descriptors and record unchanged.
- **Read:** about -16 ms after draw scaling, just under the 20 ms falsifier. Keep the ring and no-Signal-settle on.
- The waits left are 62-79 % `stage_write` (HUD Ring row): queue staging (research/53 design, `TESSERA_STAGE_QUEUE`) is next for them.
- **Pipeline warm** saved a 72.9 MB cache and 1,981 used pipelines. The next run should show `cache_loaded_bytes>0`, `prewarm_queued` about 2,000, and Unready about 0 on world entry.
- **Tee:** `<work>/tessera-traces/tee/tee-1795991313-p1540.tess`, 1,018 MiB.
  - 3 presents, 216 Executes, 0 not run, 120,422 definitions, 19,104 shaders, snapshot of 35,956 slots in 993 ms.
  - **Check first:** the tee reports 3,076 draws for 3 presents, while live had about 8,000 a present. Guess: indirect draws are not counted. Then replay it offline (`--frame1`, the command in the tee commit's report) beside the recorded lit frame.

**Keep on for every run from now:** `TESSERA_DESC_ENSURE_DEDUP=1 TESSERA_STAGE_THREADS=4 TESSERA_FENCE_RING=2 TESSERA_SIGNAL_SETTLE=0 TESSERA_PIPELINE_WARM=1` and `HUD=0 TESSERA_HUD=full`. Spot wall: 274 (live27) → 238 ms.

**RESUME HERE (2026-11-30 about 01:20).**

- **live34** (`TESSERA_STAGE_THREADS=4`, dedup, rect stage on, HUD; log `poc/runlive34-tessera-005614.log`; kernel 13).
  - Matched against livelight1's settled periods (8,034-8,145 draws):
    - copy 129-134 → **110-116 ms**;
    - wall 274-284 → **255-265 ms** (about -20 ms, -7 %);
    - about 9.1 → 7.7 µs a slot.
  - Below the falsifier (copy -30 ms): the benchmark's 2x became about 1.2x live. The HUD showed Sys CPU about 50 % against about 25 %. Guess: the readers contend on our own process's mmap lock with the title's threads.
  - **Keep `TESSERA_STAGE_THREADS=4` and `TESSERA_DESC_ENSURE_DEDUP=1` on** for future runs.
- **Spot totals at about 8,100 draws:** live27 274 → live30 265 (dedup) → live34 257 (threads), now including the 257 lighting draws a present.
- **The copy stage reads about 14,400 slots a present to find about 350 changed (2.4 %).**
  - Next big step: a **write-tracking census**. A CPU-side tool that scans once per present (for example `PAGEMAP_SCAN` with uffd-wp async) over the `desc_buffer` and `root_srv` ranges, and compares the pages the kernel saw written with the hash's changed slots.
  - Ruled-out C1 leaves "once per frame over a small set" open.
  - Proved wrong if the scan costs more than about 30 ms a present, or misses writes made through other mappings.
  - Idea source: a community post (unverified) about finding which buffers are never touched.
- **Agents in flight at wrap-up (uncommitted, in `.claude/worktrees/agent-*`):**
  - HUD v2: smaller scale `TESSERA_HUD_SCALE`, present counter, run name, drop reasons, switches row, twin/settle/skip rows;
  - live tee P2: `TESSERA_LIVE_TEE=<dir>,<first>,<n>`, for the black ground;
  - pipeline warm: `TESSERA_PIPELINE_WARM=1`, a persistent VkPipelineCache plus the used-pipeline pre-queue, for the "Unready" drops on world entry.

  Review, check and merge each as before (cherry-pick -n, tests, clippy, policy, then commit).
- **Runs still queued:**
  - `live33` (`TESSERA_FENCE_RING=2 TESSERA_SIGNAL_SETTLE=0`);
  - `liveskip1` (`TESSERA_LIVE_SKIP=3 TESSERA_LIVE_SKIP_FORCE=copies`);
  - a tee capture at the spot once P2 is merged.
- **VIctory-xmem `109cdb5`** (an agent's read, partly re-checked).
  - "Native pipelines": the title's DeserializeGraphics/ComputePipelineStateX are built from console code (off by default there, allowlist of 622 programs). tessera refuses these calls (25,450 + 2,689 a run, `tessera-shim/src/device.rs:322-330`). Candidate for the live black ground (guess).
  - Small translator ports:
    - `single_latches` (bitcode.rs; dxil-spirv recursion);
    - a 16-bit raw load at byte 3 (our `lower.rs:2297` shortcut);
    - unspill `< 105` → `<= 105` (our `ir.rs:288,291`).
  - Cherry-pick, do not re-vendor. Research/54 is still to write.
- **User preferences of 2026-11-30:** tessera HUD instead of MangoHud (`HUD=0 TESSERA_HUD=full`); no Series S.

**livelight1 (2026-11-30 00:50-01:05, the user's word; built from `64481ca`; first run with tessera's HUD, `HUD=0 TESSERA_HUD=full`): the tiled-lighting lead fails as stated.**
- Switches: `TESSERA_DESC_ENSURE_DEDUP=1 TESSERA_DEPTH_TWIN=1`, with the rectangle stage on by default. Log `poc/runlivelight1-tessera-005026.log`. Kernel count 13 before and after.
- **Measured:**
  - `indirect_topology_17` is gone from the drop line: the 257 lighting draws a present now run through the geometry stage. The drops left are `no_render_target=300` per 60 presents.
  - The 114 unready a present seen during loading were the new pipeline variants compiling.
  - `tessera-twin:` twins_made=1, failed 0, per 2 s +16 depth and +8 stencil UAV redirects, +24 conversion passes, binds_unarmed 0.
  - The user's screenshots at the spot (8,035 draws, 2,001 dispatches, 273 ms, GPU 45.5 ms): **ground and lit surfaces still black**; the HUD and the sunset draw.
  - Also from the HUD: the title renders at **3840x2160**; at the logo screen the copy stage read 2,597 slots with 3 changed.
- **Read:** the two fixes run but are not enough. Retracted: "the strongest lead for black lit surfaces" (research/53 §3).
- **Not shown:** whether the lighting draws pass their EQUAL test bit for bit.
- **Pointer:** the offline replay of the recorded frame draws the scene lit (research/26 §10), even with topology 17 untranslated. So the live black is a live-state fault, not translation.
- **Live-only candidates:**
  - the 25,450 graphics and 2,689 compute pipeline deserializes the shim refuses (`tessera-shim/src/device.rs:322-330`; xmem 109cdb5 now builds them natively, research/54 to write);
  - descriptor reads under `reach` / dedup;
  - GPU results never landed.
- **Next tool:** the live tee (plan P2), so a live frame can be replayed offline beside the recorded one.

**Merged after the runs (2026-11-30 about 00:35-00:50; CPU checks passed before each commit; nothing here has run live; all off by default).**
- `571cbf4`: the depth twin, `TESSERA_DEPTH_TWIN=1`.
- `872b11f`: `TESSERA_SIGNAL_SETTLE=0`.
  - **Retraction.** live32's 99 % waits were the Signal settle (`settle_first=…signal:4416` of 4,475), not the copy stage's writes as written below.
  - The title only sees a Signal after its Executes retire (`completed_batch`), so the wait looks unneeded.
- `e89a545`: frame skipping, `TESSERA_LIVE_SKIP=n`, with `TESSERA_LIVE_SKIP_FORCE=copies` (the safe classifier forces nearly every Execute in this title).
- `3ffbbb1`: `TESSERA_STAGE_THREADS=n`. The benchmark is 1.9-2.5x at 4 threads; 6 threads is worse.

Dry replay with the twin on (`tessera-data/r54-dry-twin-split.txt`, frame 1, measured):
- 20 depth UAVs become twins (formats 118-120, the material depth per upstream `98c654b`);
- 383 still refused are format 53 (D16 without stencil), 2 are format 19. W3b would twin D16 with a raw copy, if needed.

The native library was built from `3ffbbb1`.

**Run queue**, each on the user's word, with dedup on, and **from now on with tessera's own HUD instead of MangoHud** (user, 2026-11-30). That means `HUD=0 TESSERA_HUD=full` once Codex E lands; the launcher's `HUD` is MangoHud's switch.
- `livelight1`: `TESSERA_DEPTH_TWIN=1`.
- `live34`: `TESSERA_STAGE_THREADS=4`.
- `live33`: `TESSERA_FENCE_RING=2 TESSERA_SIGNAL_SETTLE=0`.
- `liveskip1`: `TESSERA_LIVE_SKIP=3 TESSERA_LIVE_SKIP_FORCE=copies`.

**Runs of 2026-11-30, 00:07-00:31, on the user's word (one sample each; same spot, still periods; kernel count
13 before and after every run, so no new faults).** Built from `bfc481f`; every run had `TESSERA_RECT_GS=0`.
Settled periods ran at about 8,150 draws and 2,000 dispatches a present (live32 7,925). Logs are
`poc/runlive29-tessera-000756.log`, `runlive30-…-001056`, `runlive31-…-002051`, `runlive32-…-002657`.

- **live29 (control, A8 on).** Text renders as letters (the user's screenshots). The settings menu is missing
  elements: the user's reading, details to come. World entry at present 1081: 9,989 draws, 317 ms.
  **New, `gpu_ms`:** 81-95 % of the fence wait is GPU execution.
- **live30 (`TESSERA_DESC_ENSURE_DEDUP=1`).** Eight still periods, walls 264.8-270.8 ms. Against live27 at 1081
  (8,188 draws):
  - descriptors 57.1 → 43.6 ms;
  - `desc_buffer` calls -69 %, but its ms are unchanged (+3 %): the time is the slot reads, not the calls;
  - copy +7.7 ms;
  - wall 274 → 265, inside the control spread.

  **Keep it on; it does not move the wall alone.**
- **live31 (`TESSERA_LIVE_CLASS_V=1`, dedup off).**
  - GPU 45 → 34 ms and fence 51 → 40 ms;
  - but texture conversion 0 → 87-123 ms and descriptors about 100-116 ms, so the wall is 408-452 ms.
  - Guess: CPU reads of video memory are slow.

  **Off as built.** Class V only for pages the CPU never reads (research/53 §2).
- **live32 (dedup + `TESSERA_FENCE_RING=2`).** Wall 254.8-263.6 ms at 7,925 draws, unchanged after scaling.
  `settle_before_record_n` is 4,374 of 4,417 settles: the copy stage's CPU writes to the mirror wait for the GPU at
  the start of every submission. **The ring is proved useless as built** (falsifier: wall -20 ms).
  - Next idea (guess): stage through the queue. Changed slots go into a per-flight upload ring, and the submission
    begins with GPU copies into the mirror, so no CPU write races the GPU.
- **User, 2026-11-30:** no Series S. Yes to the parallel copy stage (Codex C, worktree `../tessera-par`) and to
  frame skipping (Codex D, `../tessera-skip`, `TESSERA_LIVE_SKIP`).

**Added 2026-11-30 about 00:00.**
- **Dry replay P0.1/P0.2** (measured, `tessera-data/r53-dry-topology.txt`, three frames, CPU only):
  - topology 17 is set 7 times a frame (line 437);
  - indirect vertex+PS draws of type 0: 269 a frame (line 247). That is near live's 257 dropped and xmem's "256
    tiled-lighting draws", but which of them are topology 17 is not split yet (Codex A's counter will split it);
  - unordered access views of a depth image: 405 / 8 / 9 per frame, and 422 descriptors are left unwritten for that
    reason (lines 211, 476). The depth-twin gap is real in the trace.
- **Built and committed:** A8 swizzle `daf642a`. The native library was rebuilt at 23:49 from `main`; the launcher's
  copy is identical (`cmp`).
- **Not yet run:** live29-31, on hold at the user's choice until Codex A and B are done.
- **Earlier private VIctory tree:** a Sonnet agent read its other picture commits. Its ranking:
  1. `5cb63d8` read-backs: tessera has them, default off (`TESSERA_LIVE_READBACK`);
  2. `f3ba713`: upload title memory into a texture before the first GPU copy into it (not found in tessera);
  3. `61bfc77`: placed UAV views, mostly present;
  4. `7130d52`: a once-per-kind warning when a placed texture lies over an unlike target, which is exactly where
     `alias_matches` silently fails (`objects.rs:513`);
  5. `82ca134`: an ambient stand-in, only if indoors stays dark after the lighting fixes.
- **Workers in flight:**
  - Codex A, in worktree `../tessera-rect`: rectangles;
  - Codex B, in `../tessera-fence`: fence ring and `gpu_ms`;
  - an Opus agent: the depth twin W3 (`TESSERA_DEPTH_TWIN`, default off; the lighting gate run turns it on).

**RESUME HERE (2026-11-29 about 21:10, newest).** The flashes (live24), the read-back strobing (live25) and probably
the pool's black world (livepool1/2) are one fault in the title's exposure. research/50 (dry, measured): the exposure
draw ping-pongs two 1x1 RGBA32F history textures (`1f2`/`1f3` in the trace), writing one as a render target and
reading the other (written the frame before) as "previous exposure". **Tested in live28 (see its paragraph): both history textures are written with consistent values; next is the
luminance compute passes.** Earlier guess: live, the read of one of
the two does not resolve to the image the GPU wrote (a texture fetched from title memory, or a placed-view alias that
misses), so every second frame's previous exposure is zero. **Test:** one live run with `TESSERA_LIVE_DRAWLOG` over two
consecutive world presents, comparing for the exposure draw the image its "previous exposure" SRV resolves to with the
image the other frame's draw rendered into. CPU cuts from the live profile (live26/27) lowered record 5-9 ms but not the
wall; `TESSERA_DESC_ENSURE_DEDUP=1` is built and untried. Everything is committed (`6f6c9fc`); the native build is
`1fa45d3`; `kernel.perf_event_paranoid=1` was set by the user until reboot.


**Shared-pool copy stage (2026-11-29, CPU verified).** The pool keeps the last 4,096 changed ranges of
64 KiB slots. The renderer clears the hashes and skip predictions for the affected slots and clears
all copy-stage entries when the requested epoch is older than the retained history. Measured with
`cargo test -p tessera-pool --lib --features cpu-tests` and the renderer library's CPU suite with
`device::tests`, `compose::device_tests` and `tests::counts_records_per_opcode` skipped. The fake title
source copied one slot after a remap and all staged slots after history overflow. The effect on
livepool1's copy counters and the picture is unmeasured.

**RESUME HERE (2026-11-29 about 20:45, see the live25 and livepool2 paragraphs added at 20:35-20:45 for the newest: the flashes, the read-back strobing and probably the pool's black world are one fault, the title's exposure pass with an empty input on one buffer).** Live world at the save's spot: **330 ms a
present** (live21/24; was 608 in live19) with the launcher defaults `TESSERA_DESC_READ=reach`,
`TESSERA_STAGE_PER=present` for `desc_buffer,root_srv`. Picture: sky, sun, HUD right; ground and lit surfaces black;
**single over-exposed presents ("flashes") are in our own image, 11 of 12 on title buffer `0x500040d`** (live24 trace).
**Shared pool:** all title memory runs on it in the title (pool1-pool4; spanning runs `a22f133`, direct copy `07eebae`,
DirectStorage repair `eafc9e4` all measured right); the renderer on the pool (research/48 steps 1, 3, 4, `12920db`,
`6429c7b`) draws the **world black** (livepool1), cause not found (candidates A/E/D in the livepool1 paragraph).
**Proposed checks:** (1) `TESSERA_LIVE_READBACK=1`, landing small GPU copies into title memory (tests the exposure guess for the flashes, research/49 C); (2) a `tessera-pool:` bind counter line and `TESSERA_POOL_KEEP_BINDS=1` (tests candidate A). **Next runs, each requiring approval:** live25 with read-back and `TESSERA_LIVE_PRESENT_TRACE=1` (flashes stop or `rb=` jumps on flash frames), and livepool2 with the counters and `TESSERA_POOL_KEEP_BINDS=1`. Never edit a running launcher. `TESSERA_DESC_COUNTERS=1` costs about 6 us a slot. Clamp option (b) moved nothing in live24.


**Historical handoff, 2026-11-29 about 18:00.** Both sides were built from `6abc36d`. Check the later dropped-draw logging change with `git log --oneline d59f809..HEAD` and `git show`. Repeat renderer tests and strict Clippy, then rebuild the native side outside a game run. **Queued runs, one change per approved run at the same loading scene and saved checkpoint:**
1. `RUN=live20 MAX_PRESENTS=1100 PRESENT_EVERY=60 TESSERA_DESC_READ=reach sh tools/run-tessera-live.sh`
   with `RUN=live20 sh tools/mem-sample.sh`: the bounded descriptor read. If the picture matches live18
   and live19, `desc_heap` (187 ms a present in live19) should fall to a few ms in `tessera-stage:`. If
   surfaces or textures that were right go missing or stale, it is not safe as built.
2. The same without `TESSERA_DESC_READ` and with `TESSERA_TEX_REFRESH_MB=64`: the letters. Text right
   means the glyph atlas was stale under the refresh budget.
3. A world run with `TESSERA_LIVE_DRAWLOG` over a few world presents: the placed-view lines print whether
   the alias matched for the light and sky views (black lit surfaces, the fork's `resource.rs:1445-1451`).
Without a game: the three-frame card run of `research/26` section 6 for the white area (exposure
history); a card run needs the user's word too. **State in one breath:** the intro is right at 26 to 27
presents a second (the forks hold 30); the world draws without a device loss at about 608 ms a present
at the heavy spot (twenty times from the goal) with a right sky, black lit surfaces and blocked short
letters; the view table and the video memory no longer grow; private memory grows about 4.8 MiB a second
while drawing. The largest costs left in the world: the copy stage 391 ms (`desc_heap` 187, `desc_buffer`
110, `root_srv` 87), descriptors 97, fence 64, record 42. The likely reason the world has no lighting is
that GPU results never reach title memory (exposure read-backs) and that light textures read through
placed views are not shared; both are named in the fork's comments. `docs/PROGRESS.md` has the bars.

**Sourced.** R0 is in [reference/forks.md](reference/forks.md). It covers the five local heads; the three
independent histories are compared by mechanism. The first R2/R3 pass is in
[reference/gpu-audit.md](reference/gpu-audit.md), including both meanings of 5 and the fork's lazy texture
path. The changes in this handoff cover indexed placed SRVs/UAVs, SRV component mapping, console point mip
selection, static pipeline sample masks, blend defaults, copy footprint offsets, 2D attachment clears,
matching 2D color resolves, and current root-table addresses. The audit names the switches and tests.

**Measured on the CPU.** Verification uses `cargo test --offline -p tessera-proto --features std`,
`cargo test --offline -p tessera-shim -- --test-threads=1` (one ledger test is flaky in parallel), and
`cargo test -p tessera-render --lib --offline -- --skip device::tests --skip compose::device_tests
--skip tests::counts_records_per_opcode`.
The renderer command must run outside the sandbox for its existing `process_vm_readv` test. Strict Clippy
uses `--all-targets --no-deps -- -D warnings` on the touched crates, and `sh tools/policy-check.sh`
runs before each commit. After the presentation batch the suite passes 58 proto, 97 shim and 93 renderer
CPU tests; the renderer also has two compose card tests, run deliberately (below) and skipped by the
command above. One shim benchmark and three renderer benchmarks were ignored.
No game, Wine server, replay or launcher build ran in this batch; the only card runs were the compose tests.

**Resume here.** The presentation rows of the audit are now done (see the table below): the retail plane
fields are on the wire, the draw log prints them at every logged present, and the renderer composes a
second plane and crops a source rectangle. Next: **runtime index reach** (the deferred slots and view
kind 5 of the intro, `research/37`), then the remaining open rows of the audit (plane/min LOD, instance
step rate, sample quality and dynamic masks, depth/rasterizer gaps, unfinished synchronization). Live
picture correctness remains unmeasured on all of this. A1, A3, R1, T3 and R4 remain open. The placed
payload is already shared by the shim, recorder patch and renderer, so it is one finished part of A1.

**Sourced for the next tasks.** A3 starts at `crates/tessera-render/src/submit.rs` `release_now`.
Image owners/caches include `objects.rs`, `textures.rs`, the draw list and descriptor mirror.
The descriptor buffer stores raw image-view handles, so the release path must invalidate affected
slots and compare-skip stamps before destruction. R1 historical `diag.rs` output only has top-N
cumulative unfilled-slot counts, capped refusals and aggregate filled calls. Missing phase counts
must be marked unknown. Measured by parsing `at=present` lines in the external card run 8 log
(`rg '^content .*at=present' …/r26-8.txt`), T3 has 117 tagged targets, 115 with numbers and two
unconverted. Keep that log and any derived baseline outside the repository.

**Gate 1 ran (live9, 2026-11-29 15:36, the user's word).** `RUN=live9 MAX_PRESENTS=300 PRESENT_EVERY=100
TESSERA_LIVE_DRAWLOG=200:204`, the save copy, the title's own window. Log `poc/runlive9-tessera-153645.log`;
summary collected; kernel log 0 before and after. **The first screen is no longer black.** Measured at
presents 200 to 204: the presented images `#40d`/`#40e` and the intermediate `#1038d` all hold content
(327 distinct values, 0.29 % of pixels differing from a dark commonest — the fork's first-screen shape:
dark with prompts); no flat intermediate in the logged window; "unsupported kind 5" is now empty; the
deferred slots are 1,900 (named, 3 hit per sync); the plane record says one plane, whole-resource source
rect, full-screen placement in normalized 0 to 1 units (so the title uses no crop or placement here — and
the dest units are now sourced). The user saw the window flicker with content, then freeze. The run ended
by itself: **the scope's 24G memory cap killed it at 103 s** (exit 137; rss 12G at 90 s; kernel log clean).
Memory suspects now measured: 29.77 million view definitions made, 625 command lists made and 0 freed,
25,450 `DeserializeGraphicsPipelineStateX` + 2,689 compute deserializes counted as unfilled calls.
Pictures `tessera-data/live/present-000{100,200,300}.png`: 100 differs from 200 and 300 (motion early),
200 and 300 byte-identical (a static picture after). **Player observation, 2026-11-29:** the intro was missing and the window flickered. The first-screen prompts were sharp and correctly placed at the lower right on a flat dark background. The window went black again while gameplay continued and MangoHud stayed frozen. **Measured afterwards on the saved pictures** (`magick ...
-format '%k'`): present 1 is flat black, present 100 is the prompt screen (327 colours, the same as the
user's screenshot), presents 200 and 300 are **flat black (1 colour)**. So "200 and 300 byte-identical"
meant two black pictures, not a static screen, and the picture was lost between presents 100 and 200.
The draw log at presents 200 to 203 gives the intermediate `#1038d` 327 distinct values but the presented
`#40d`/`#40e` only **3** distinct values with the same share of differing pixels: the earlier sentence
that the presented images "hold content (327 distinct values)" was wrong for the presented images. Why
the saved picture is flat while the log counts 3 values is not known. Also measured in the log: the
present limit was reached at 16.6 s (15:37:04), after which no GPU work is submitted; the title went on to
present 2,700, and executes per 300 presents rose from 600 to about 7,000 between presents 1,200 and
1,500 (the world). The MangoHud freeze fits the present limit, not the kill at 103 s; the black came
before the limit.

**Live run 10 (2026-11-29 15:46, the user's word): the intro draws.** `RUN=live10 MAX_PRESENTS=300
PRESENT_EVERY=10 TESSERA_LIVE_DRAWLOG=95:205`, log `poc/runlive10-tessera-154603.log`, ended through the
Wine server after the limit, kernel log 0. Measured on the 31 saved pictures (`magick -format '%k'`):
presents 1 to 70 flat black, 80 to 110 the prompt screen (327 colours), 120 one flat non-black colour,
130 to 300 the intro (5,600 to 1.1 million colours; contact sheet of 130, 170, 180, 200, 240, 300: the star row, the star burst, and four painted scenes). The player saw pronounced
glitches and stuttering in the intro before it froze at the 300-present limit. The pictures show a band
near mid-height with displaced rows (180, 200, 240, 300) and coarse colour steps (170, 240). Causes not measured. Guesses: the per-present texture refresh budget (`30eb38a`) leaves a
video frame half old and half new; the stutter is at least partly the draw log's readbacks (MangoHud
19 FPS in the user's screenshot against 30 in live9). **Live9's black pictures at 200 and 300 did not
recur**: live10 was past the prompt screen by present 120. A guess for live9: the title was still on
the prompt screen at 200 (its intermediate held the prompts) and the presented image was a fade; the
prompt waits for input, so the two runs do not share a timeline. The composite draw is
therefore not shown to be at fault.

**Live run 11 (2026-11-29 15:49, the user's word): the intro is clean with the refresh per submission.**
`RUN=live11 MAX_PRESENTS=600 PRESENT_EVERY=20 TESSERA_TEX_REFRESH_PER=submission`, no draw log, log
`poc/runlive11-tessera-154958.log`, ended through the Wine server after the limit, kernel log 0. Observed on
a contact sheet of presents 120 to 600: the prompt screen to 180, then the star row, the eagle, the painted scenes and the publisher's logo at 520 to 600. There was **no displaced band and no coarse colour**
at that scale. One run each way, and the two runs also differ by the draw log, so the per-present refresh
budget (`30eb38a`) is the suspect for live10's band, not yet the proven cause. The user saw fewer glitches, with
flicker and stutter still visible. **Flicker, measured:** presents 380 and 440 are flat
(1 colour, all zero) between full pictures at 360, 400, 420 and 460: 2 of the 21 intro pictures sampled
are empty frames. Cause not known. **Stutter, measured:** the shim's rate was 18 to 20 presents a second
from present 240 to 600 and 29 after the limit, without a draw log, so the draw log was not the cause
(that guess is withdrawn). The cost line at present 241: 3,156 ms for 60 presents (52.6 ms each), idle
6 ms, copy stage 1,667 ms, descriptors 167 ms, texture conversion 107 ms (268 conversions, 1.06 GB),
`tex_refresh` about 380 ms: the live thread is saturated in the intro and the copy stage is over half.

**Memory, checked without a run (2026-11-29 about 16:00, three agents; the key lines re-run by Claude).**
*The 24G cap did not kill live9.* Measured: `journalctl -b` has `run-p727112-i749935.scope: Consumed
6min 38.023s CPU time over 1min 48.988s wall clock time, 14G memory peak, 1G memory swap peak`, and no
`out of memory`, `oom-kill` or `Killed process` line since 15:30 (count 0). What ended live9 at 103 s is
not known; its log tail is the same as that of runs ended with the Wine server. The figure "rss 12G at
90 s" has no source in the log: rss lines stop at the present limit (2,954 MiB at present 300). Every
sentence in this file that says the cap killed live9 is wrong. *What the logs do show* (an agent's
tables, not re-checked): rss sits at 3.4 to 3.8 GiB at present 600 in six runs; live8 went from 3,420 to
10,321 MiB between presents 600 and 1,200 (two points, about 82 MiB/s, entering the world); scope peaks
of the eleven live runs are 6.5G to 14G, and null-backend runs peak at 9G to 15.7G. The old build held
11 to 14 GB rss over ten world minutes (`NOTES.md` lines 731, 806). Whether tessera's rss flattens in
the world is not known. *One unbounded structure, sourced:* the shim gives each view definition a new
index (`tessera-shim/src/definitions.rs:251-262`) and the native side keeps every one
(`tessera-render/src/objects.rs` `define_view`); nothing removes an entry. An agent's arithmetic: 80 to
176 bytes each, so 2.4 to 5.2 GB for live9's 29.77 million. Not measured. The command lists, the batch
queue (8 deep), the pipeline deserializes (nothing stored) and the saved picture are bounded by the
agent's reading. *Made for the one run that measures it:* `tools/mem-sample.sh` (reads `/proc` and the
scope's cgroup from outside every 2 s: anon, file, shmem, the cap's events; `--summary` gives slopes)
and a `tessera-mem:` line every 300 presents, also after the limit (rss, view entries, capacity, words).

**Live run 12 (2026-11-29 16:00, the user's word): the growth is real and it is the native view table.**
`RUN=live12 MAX_PRESENTS=600 PRESENT_EVERY=300` with `RUN=live12 sh tools/mem-sample.sh` beside it; log
`poc/runlive12-tessera-160055.log`, samples `poc/mem-live12-160055.tsv`; the user played blind into the
world (by the sound cue, at about 60 s); ended through the Wine server at 261 s; kernel log 0; the cap's
events `max`, `oom`, `oom_kill` stayed 0. **Private memory of the process (RssAnon + VmSwap), MiB:**
2,401 at 30 s, 4,689 at 60 s, 7,177 at 90 s, 9,529 at 120 s, 12,206 at 150 s, 14,467 at 180 s, 16,925
at 211 s, 19,528 at 241 s: about 82 MiB a second from 60 s on, with no flattening. Rss alone looked
flat at 13 GiB from 120 s only because the machine ran out of memory (MemAvailable 862 MiB at 241 s)
and the rest went to swap (the scope's swap 10.9 GiB at 241 s). **The view table, from the `tessera-mem:`
lines:** 21,152 entries at present 600, 8.0 million at 1,200, 33.4 million at 2,400 (100.9 s), 115.8
million at 5,400 (254 s): about 24,000 definitions a present in the world. Its description words are
2,862 MiB at present 2,400 and 10,005 MiB at 5,400; its slots (48 bytes each) are 1,530 and 5,300 MiB.
Slots plus words: 4.4 GiB at 100.9 s, 15.3 GiB at 254 s, a rise of 10.9 GiB, against a rise in private
memory of about 11.3 GiB between 100 s and 241 s. So the table accounts for nearly all the growth in
the world in this run (one run; allocator overhead per entry not counted). Shared memory in the scope
peaked at 6,602 MiB at 88 s and fell to 2,700 as it was swapped. This run did no GPU work after
present 600, so the renderer's own growth while drawing the world is still unmeasured. The user saw the
intro glitch slightly and stutter (default refresh budget: the second glitchy run with it on,
against one clean run with it off).

**Live run 13 (2026-11-29 16:13, the user's word): deduplication is not enough.** The shim now gives an
identical view definition its old index (`cda0b69`, `TESSERA_VIEW_DEDUP=0` restores; map capped at
262,144). `RUN=live13 MAX_PRESENTS=600 PRESENT_EVERY=10 TESSERA_TEX_REFRESH_MB=64`, the sampler beside it,
log `poc/runlive13-tessera-*.log`, ended through the Wine server at about 105 s, kernel log 0. Measured
at present 2,100: `view definitions made 23312999 (seen 29073174, hits 5760175, map entries 262144, past
the cap 23050805)`: 20 % hits, the cap full, the native table at 23.3 million entries and growing about
17,500 a present (live12 at present 2,100: 27.0 million). **A scout of the local forks says why**
(sourced by it, the tessera lines checked by Claude): constant buffer views carry that frame's
constants address, so they are new every frame; the older codebase gives them and placed views no table
entry and packs the address into the slot's record (an earlier private VIctory tree, `descriptor.rs`
`constant_words`, `words_for`; the same growth is described in `victory-linux-nvidia` `descriptor.rs`
about lines 907 to 950; `victory-coolfox-linux` `8cdc9aa` masks padding in placed descriptions).
Tessera's proto and renderer already decode `ViewRecord::Constant` and `ViewRecord::Placed`
(`tessera-proto/src/views.rs`, `tessera-render/src/descriptors.rs` 551, 645); the shim never emits them.
An agent is implementing that (`TESSERA_VIEW_INLINE`). **The refresh budget:** with
`TESSERA_TEX_REFRESH_MB=64` (nothing can be deferred) the intro pictures are clean on a contact sheet of
every 20th present, with one empty frame; so two clean runs without an effective budget (live11,
live13) against two glitchy with it (live10, live12). An agent's reading of `textures.rs`: the budget
never splits a texture, it only makes whole textures late, so a displaced band would need a torn read
that a late revisit repairs slowly. A torn read remains unmeasured. The last pictures (580, 600) show a splash screen with a painted figure, the first picture past the intro. The forks hold 30 fps through the intro, splash screen and settings menu, which is the target for tessera (18 to 20 presents a second in live11).

**Correction (2026-11-29, found by a second model's read of the logs, the three checks re-run by
Claude):** the statement above that the presented `#40d`/`#40e` had "only 3 distinct values" at
presents 200 to 203 of live9 is wrong. Claude cut the log line at 330 characters; the full line reads
`content color-00040d ... distinct=327`. Also the draw log's tag is the present number minus one
(live10: `p119 PRESENT` is followed by `wrote ...present-000120.png`), so live9's lines p200 to p203
describe presents 201 to 204, after the flat picture at 200. There is no "flat picture against 3
values" puzzle. The same report (not otherwise checked): every flat picture measured is exactly
(0,0,0,0) with alpha 0 while good ones have alpha 255; in live10's 110 logged presents the title
always made its composite draw into the presented buffer; the content clause is printed only for the
first 12 logged presents and the last, so no log so far covers a flat present. Its proposed line, to
add: at each kept picture print the content summary of the presented resource and of the frame's
intermediate targets (presented flat with the intermediate full means the renderer lost it; both flat
means the title's frame was empty).

**Live run 14 (2026-11-29 16:22, the user's word): A GPU FAULT ON ENTERING THE WORLD. No further run that
draws the world without the user's word for that run.** The shim now writes constant buffer views and
placed views whole into their slots (`9c4baed`, `TESSERA_VIEW_INLINE=0` restores, `constant`/`placed`
select one; `TESSERA_PLACED_PADDING=0` keeps padding words in the shape key). `RUN=live14
MAX_PRESENTS=1800 PRESENT_EVERY=50`, the sampler beside it, log `poc/runlive14-tessera-*.log`. At
16:22:57 the kernel logged ten `amdgpu ... [gfxhub] page fault` lines, then `ring gfx_0.0.0 timeout`,
`Ring gfx_0.0.0 reset succeeded`, `device wedged, but no recovery needed`. The log: `radv: GPUVM fault
detected at address 0x8000e0200000`, `CLIENT_ID: (SQC (data))`, `RW: 0`, `PERMISSION_FAULTS: 3`,
`MAPPING_ERROR: 0`; then `tessera-live: DEVICE LOST: vkQueueSubmit ... 1897 executes, 917 presents so
far`; the process ended by itself with status 87; the desktop stayed up. Present 900 is where the world
began in this run (rss 3,589 MiB at 600, 8,198 at 900; image memory 292 to 472 MiB; the indirect clamp
lines start). **Cause not known.** The world had not been drawn since the morning's runs 7 and 8, which
did not fault; since then came the nine 2D fixes, the presentation batch, deduplication and the inline
records. The padding masks of the inline placed path were written from memory of the D3D12 layouts and
not checked against a reference. **The view counters up to present 900:** `view definitions made 9663`;
`constant 19875/0/1/19874/1` (seen/hits/table entries/inline/unfit), `placed 193223/0/0/193223/0`,
`shader 7566/1584/5982/0/0`, `unordered 1980/8/1972/0/0`, `target-rtv 584/0/584/0/0`, `target-dsv
1094/0/1094/0/0`; shapes held 11,586 (found again 181,637; 179,166 placed views had a padding word
set). So before the world the native table held 9,663 entries, and placed views are the large kind.
Whether memory is flat in the world is still unmeasured: the run ended at its start.

**The intro in the forks, from a scout (2026-11-29; its citations not yet checked):** the forks are also
copy-based; they ask Windows write-watch which pages the title wrote and read only those
(an earlier private VIctory tree, `victory-gpu` `texture.rs` about 1242 to 1262, `watch.rs`), refresh only the
textures a submission samples with no budget, re-hash a video ring's textures at every check for 64
frames (`texture.rs` 114 to 127, written after the boot-logo video flickered), and pool upload buffers.
The title decodes its video itself (`Bink2Scarlett.dll`, CPU stores). Tessera's intro present of
52.6 ms (live11) holds `root_srv` 19 ms (160,560 slots read, 75 changed, per 60 presents),
`tex_refresh` 6.3 ms and texture upload 6.1 ms. No fork mechanism explains the (0,0,0,0) frames.

**Live run 15 (2026-11-29 16:27, the user's word): the growth is gone with the renderer idle.** `RUN=live15
MAX_PRESENTS=600 PRESENT_EVERY=300`, the sampler beside it (`poc/mem-live15-*.tsv`), the same shape as
live12, the user in the world by about 60 s; ended through the Wine server at about 245 s; no new line
in the kernel log (13 before and after, all from live14); the cap's events 0. **Private memory
(RssAnon + VmSwap), MiB, live12 against live15:** 60 s 4,689 / 2,942; 120 s 9,529 / 2,960; 180 s
14,467 / 3,001; 240 s 19,356 / 3,016. Least-squares slope from 60 to 240 s: 81.5 MiB/s in live12,
0.5 MiB/s in live15 (90 samples each). The native view table: 9,542 entries at present 600, 9,861 at
7,500 (live12: 115.8 million at 5,400). The shim's line at the end: `constant 53555267/0/1/53555266/1`
(seen/hits/table entries/inline/unfit), `placed 126928231/0/0/126928231/0`, `shader
7730/1584/6146/0/0`, `unordered 2007/8/1999/0/0`; shapes held 28,278 of a 262,144 cap, none refused;
89.35 million placed views had a padding word set. So in the world about 70 % of view definitions
are placed and 30 % constant, and both now cost no table entry. The log's `rss_mib` still rose from
7,942 at present 1,200 to 9,453 at 7,500 while RssAnon stayed at 3.0 GiB: the rise is not private
memory (shared and file-backed pages; the scope's shmem sat at 6.7 GiB). Machine memory available
stayed near 7.3 GiB. **Not covered:** the renderer drawing the world (live14 faulted there), and
whether the inline records give the right picture in the world.

**The gameplay copy stage, from a second model's read of runs 7 and 8 (2026-11-29; four items re-checked
by Claude: the run 8 line at present 1,141 and three code citations).** Checked: `desc_heap=2243/1363744/
1346352/12620/10137.9/608/1309878/10019` per 60 presents, so 22,439 slots read, 210 changed, 169 ms and
167 changed re-reads a present; `root_srv` 10,882 read a present. Checked in code: descriptor sync stages
the whole heap span at every submission (`descriptors.rs` `sync`, `world.for_each_part(start, total)`,
`world.rs` `for_each_part` calls `stage_site` first); a root SRV's window is the rest of its buffer,
uncapped by default (`rootwin.rs` `window`). Not re-checked: the share of slots read that were
unchanged is 98.95 to 99.13 % for `desc_heap`, 97.7 to 98.8 % for `root_srv`, 99.6 % for
`desc_buffer`; the reach set of a submission (root-table windows, `lists.rs` 1467 to 1517,
`reach.rs`) exists and is used only to order host writes, never to bound the read, and a shader that
names the whole heap makes a submission heap-wide; the older codebase reads the same rest-of-buffer
for a root SRV (its 1 MiB cap left 1,452 of 2,021 vertex streams stale) and differs only in asking
the write-watch which 4 KiB pages changed; `coasting` patches six store instructions in the title and
two of its memcpy call sites so that each store marks a byte in a slot map, with a fault fallback for
the stores it misses. Unknown, each with a cheap answer: which heap regions change within a present
(a log line), whether gameplay submissions are heap-wide (a log line), whether this title build has
coasting's instruction bytes at its offsets (a byte compare of the dump, no run).

**The live14 fault, read without the card (2026-11-29, an agent; three citations re-checked by Claude:
the switch `TESSERA_INDEXED_PLACED_VIEWS` at `descriptors.rs:567`, `robust_buffer_access = FALSE` at
`device.rs:262`, and the same fault signature in `research/08`). The cause is NOT established.** The
access is a shader's scalar read. The log has no address range to place 0x8000e0200000 against
(`TESSERA_ADDRS` was not set). `research/08` records the same signature in the replay of 11-28, where
the address lay past the end of the resource descriptor buffer and the cause was a descriptor index
past the host array. The CPU guards did not fire (`preflight refused 0`): descriptor-buffer slots,
root views and indirect entries are bounds-checked; the one path with no check is the descriptor
buffer's base plus an index the shader computes at run time. At world entry live14's indirect clamp
lines differ from runs 7 and 8 from the fifth line on: passes that gave 0 work units there give
hundreds of thousands here (quoted in the agent's report; the scene is uncontrolled). **Suspects, in
the agent's order:** (1) `9f58212` with `935a742`: before them a placed view was refused as "view
kind 5" and became a null descriptor; now it is a real buffer or image descriptor, so GPU-driven
passes read real data and may compute indices they never computed before; (2) the inline records
`9c4baed`: both paths were compared view for view and the masks checked against the native readers
word by word, nothing found; (3) deduplication; (4) the other 2D fixes: no shader-visible address
changes. **Guards named:** refuse draws whose shader indexes the whole heap (`built.tables.heap_wide`
in `lists.rs` `push`; it would drop much of the world), or clamp the heap index in the converted
shader to the reserved null slot `heap_count - 1` (`lists.rs:1541`), counting hits. **To attribute it
a GPU run is needed:** `TESSERA_ADDRS=1` with a draw log at the fault, or an A/B with
`TESSERA_INDEXED_PLACED_VIEWS=0`.

**The intro in `victory-linux-nvidia`, and a port plan (2026-11-29, a scout on that fork at `d909837`; the
citations marked * re-read by Claude). The user's point: the forks already hold 30 fps in the intro,
the splash and the settings menu, so this is porting, not research.** The fork's docs record no intro
frame time; the 30 fps is the user's observation. *A video plane has its own path there, which an
earlier private VIctory tree lacks (0 matches for `movie_plane`): `Staging::movie_plane()`
(`victory-gpu/src/texture.rs:1241-1253`: a 2D, one-mip, linear R8 texture with one footprint) sends the
upload through a pooled buffer owned by the list that samples it; `fill_plane` (`texture.rs:965`) reads
the whole plane straight into that mapped buffer when the submission runs, with no watch, hash, hot
rule or budget, and the list's own copy uploads it; nothing waits. The authors' comment at
`texture.rs:800-802`: "The video decoder cycles CPU-written linear plane buffers. Keep a dedicated
per-list upload buffer through the list's GPU fence so concurrent frames never overwrite each other or
stall on staging hashes." *Other memory: one `GetWriteWatch` with reset per submission over the union
of the ranges it refreshes (`watch.rs:1170` `ask_once`), a journal of which asking found each 64 KiB
page written, and `nothing_new` (`watch.rs:1524`, `shadow.rs:3881`) so an unchanged window costs stamp
compares and no read; the root SRV window is the rest of the buffer, uncapped, as in tessera. *The
vendored memory layer in tessera already reserves like the fork (`vendor/victory-hle/src/modules/
xmem.rs:122-127`: `MEM_WRITE_WATCH` on constrained reservations that are not placeholders). Not
re-read: physical-page views cannot be watched and use read-only guards with a fault handler; Wine
answers a write-watch query through userfaultfd and `PAGEMAP_SCAN` under one lock, and the fork's
authors note "12 ms for some of the title's heaps" (`watch.rs:716-719`); pacing is the title's own
33.3 ms clock; the fork has no answer for an all-zero frame. **The plan, in the scout's order:** (1) a
probe in the shim: one `GetWriteWatch` on the root SRV window and on each video plane, log the return
code, which says whether those ranges are watchable at all; (2) the movie-plane read in `textures.rs`
(native, no new infrastructure): check `texup_ms` (366.9 per 60 presents in live11) and the band;
(3) the journal, for `root_srv` (1,142.8 ms per 60 presents: read should fall from 160,560 slots
toward the 75 changed) and `tex_refresh`. **Also measured today:** `coasting`'s nine patch windows all
match the title's exe on disk for this build. Whether preparing the exe as a DLL moves them remains
unchecked. A `tessera-reach:` line per period
(`076ce0f`) compares each submission's reach with the descriptor heap read; no run has produced it yet.

**Write-watch for tessera, from a second model's read (2026-11-29; four items re-read by Claude: the old
build's note, the ruled-out item's last line, the vendored facade's header, the live15 log's
reservation kinds).** Checked: the old build's own measurement, `NOTES.md` 885-888, run 28 gameplay:
"~1,780 watches, 120-165 ms, ~11,500 MB checked, 99.3 % unchanged ... Refresh cost follows bound size,
not written bytes"; `02-ruled-out.md:64` says the kernel-watch result "does not rule out kernel
tracking when asked once per frame over a small set"; in tessera nothing asks the watch
(`vendor/victory-gpu-facade/src/memory_notices.rs` header) though the reservations are still made
with it; live15 logged 8 reservations of kind 0x203000 and 5 of kind 0x42000. Not re-checked: the
0x203000 commits (5,227 MB in all) are write-watched and the 0x42000 placeholder windows, filled
with physical-page views, are not; the root SRV buffer's address lies in a watched commit at
0xe00000000; the descriptor heap is the title's frame-allocator memory inside a placeholder window,
so probably NOT watchable (guards, a native per-view watch, or `coasting`'s patched stores would be
needed there); tessera's copy stage names about 2.75 GiB a present against the 11.5 GB the old
build asked about; write-watch under Wine 11.20 was shown to work in a prefix test and its cost was
only ever measured inside the old build. Its verdict: within reach mechanically, undecidable without
a measurement of the asking cost in tessera's shapes. The probe `f95c0b1` measures that in a run.

**Live run 16 (2026-11-29 17:01, the user's word): write-watch is refused for the three big sites; the
movie-plane path gives a right picture and no speed.** `RUN=live16 MAX_PRESENTS=600 PRESENT_EVERY=20
TESSERA_WATCH_PROBE=1`, log `poc/runlive16-tessera-170100.log`, ended through the Wine server at about
160 s, no new kernel line (13 before and after). **The probe (`tessera-watch: sites`, cumulative at the
end):** `root_view ranges=363 watchable=0 not_watchable=363`; `descriptor_heap ranges=16 watchable=0`;
`video_plane ranges=9 watchable=0`; `texture ranges=2357 watchable=569 not_watchable=1788`;
`vertex_buffer ranges=1350 watchable=59`; `index_buffer 1 of 1`. Every refused range printed has
`last_error=87` and `type=0x40000` (mapped: a view of physical pages) or `0x20000` (private, the
small heaps). So `GetWriteWatch` cannot serve `root_srv`, `desc_heap` or the video planes, the sites
that cost the most; a second model's guess that the root view buffer was watchable is wrong. Where it
is allowed the asking was cheap: 120 calls a period over one 40 MB texture range, 5.2 to 5.3 ms in
all (44 us a call), 0 pages written. **The root views of the intro:** bases 0x769ff80, 0x76bff80,
0x76dff80, 0x76fff80, each 0x20000 after the last, each window running to the same end 0x12460000
(about 174 MB), and the view heap at 0x6b60000 + 0x2600000 holds those addresses: the window the
renderer reads is the rest of the title's frame-allocator region. A guess from the 128 KiB step: the
shader reads far less than the window. **Movie planes (`a520cf0`):** `tessera-planes: on=1 per=present
planes=9 ... partial=0 unreadable=0 failed=0 untransitioned=0`; per 60 presents `plane_n=540`,
2.29 GB, `plane_ms` 363 to 380, `texup_ms=0`, `texconv_n=0`, but `fence_ms` 205 to 213 (37.4 in
live11) and `copy_ms` 1,352 to 1,508; the rate stayed 19 to 20 presents a second with the probe on.
The pictures (every 20th, seen by Claude on a contact sheet): the whole intro right, no shear, no
wrong colour, no empty frame before the end (580 and 600 are flat, after the logo). The user saw freezes
and stutter. **Reach, intro only** (the line is printed only while executes run, so the world gave
none): `syncs=60 whole=0 bounded=60 ... reach_parts=60/1`: each sync's reach touches 1 of the heap's
608 parts, with 1 to 15 changed parts outside it per 60 presents. **Memory:** view entries 9,878 at
present 3,600; flat again.

**Live run 17 (2026-11-29 17:07, the user's word): the world draws live, with no fault.** `RUN=live17
MAX_PRESENTS=1500 PRESENT_EVERY=50 TESSERA_ADDRS=1`, the index clamp `c7eb35d` on, log
`poc/runlive17-tessera-170710.log` (259 MB), ended through the Wine server at about 330 s; the kernel
log has 13 fault lines before and after (all from live14); no `DEVICE LOST`, no `GPUVM`. The world
began near present 840 (50 s). The log holds 1,304 indirect clamp lines (live14 lost the device after
33) and 721,159 draw and dispatch lines. So the run went far past live14's fault point; one run, and
it does not show that the clamp is what made the difference (the clamp counts no hits). **It was very
slow:** MangoHud showed about 5.3 to 5.8 s a frame in the user's screenshots; the run did not reach
present 901, so there is no cost, stage or reach line for a world period. Address logging wrote two
lines per draw and pipelines were being built for the first time (`dropped 35575 (unready pipelines
15477, ...)` at present 850); how much of the time those two are is not measured. **The picture, from
the user's three screenshots:** real geometry (a skyline, poles, power lines, trees, buildings); the
lower two thirds blown out to white (the white area of open issue 4, now live); sky tones wrong and
changing between frames (black clouds on grey, then white clouds); a tip box in the right place with
right button glyphs and text in which the same letters are solid blocks each time (o, e, a, n, r)
while others draw. A guess for the letters: the glyph atlas is shown stale (a texture the title
rewrites, waiting its turn under the refresh budget). The user compared the picture to the first day.
The forks are six days old (tessera's repository began 2026-11-28). The last pre-world period (present 781)
still shows `root_srv=60/153277/153225/4345/1475.5/2781` and `reach_parts=63/2` of 608 with
`changed_out=616`.

**Guards in `victory-linux-nvidia`, from a scout (2026-11-29, not re-read by Claude).** For memory the
kernel will not watch, the fork makes 64 KiB blocks read-only after copying them and a vectored
handler opens a block at the title's first write (`victory-gpu/src/watch.rs` 9-15, 2847, 3217, 3999,
3415); aliases of a physical page are protected together (3145, 3173); a block opened in the last
3 ms rests. An unchanged window then costs bit tests and no read (`nothing_new`, 1524). Its comments
name "the title's 174 MB heap" as guarded view memory (2850-2853), which is case R's region. The
descriptor heap is tracked the same way (`descriptor.rs` 1684, 369) on a thread of its own; the fork
has no store patching. Numbers: the authors' "some 5 us" a protection change and 590 write faults a
frame (`titlewrite.rs` 7-10); the old build on this machine, `NOTES.md` 1283: 366 opening faults a
frame cost 75.4 ms, about 230 us each. No intro measurement of the fork is recorded anywhere. A port
needs the runtime's memory notices again (listed in `vendor/victory-gpu-facade/src/memory_notices.rs`).
Unproven here: `VirtualProtect` on these views, their aliases, the fault count and cost, writes that
bypass faults (page-list reads, the shim's own stores).

**Live run 18 (2026-11-29 17:22, the user's word): the first honest numbers for a drawn world.** `RUN=live18
MAX_PRESENTS=1100 PRESENT_EVERY=60`, no address logging, the clamp on, log
`poc/runlive18-tessera-172253.log`, samples `poc/mem-live18-*.tsv`; reached the limit at 198 s and was
ended through the Wine server; kernel log 13 before and after; no device loss. 2.24 million draws
issued by present 1,080. **Cost per present, from the 60-present lines** (period at 901 / at 1,021):
wall 794 / 956 ms; executes 42 / 47; draws 12,443 / 7,249; copy stage 452 / 464 ms; `post_ms`
115 / 292 ms (what it covers is not yet read); descriptors 87 / 68 ms (`desc_write` 74 / 55);
record 60 / 56 ms; fence 57 / 51 ms; submit 8 / 12 ms; idle 2 / 3 ms. A lighter period at 961:
334 ms, 14 executes, 3,781 draws. **Copy stage by site, per present** (901 / 1,021): `desc_heap`
226 / 300 ms (24,770 / 27,616 slots read, 209 / 152 changed); `desc_buffer` 121 / 90 ms;
`root_srv` 96 / 66 ms; the rest under 8 ms together. **Reach, the first gameplay numbers
(`tessera-reach:`)**: at 1,021, `syncs=2750 whole=0 bounded=2750 empty=451`, `reach_parts=15788/45`
of 608: no submission is heap-wide, and a sync's reach touches 5.7 of the heap's 608 parts on
average (45 at most), 451 syncs reach nothing; at 901 it is 7.6 on average, 92 at most. Changed
parts: 84 inside the reach, 9,024 outside it (901: 121 and 12,413): nearly every change lies
outside the reach of the submission that reads it, so a read bounded by reach would leave those for
the submission that reaches them. Changed re-reads cluster in parts 160 to 607. **Memory with the
renderer drawing:** private memory 2,789 MiB at 40 s, 3,899 at 80 s, 5,055 at 160 s, 5,442 at 200 s:
about 13 MiB a second in the world, not flat (the view table stayed at 9,775 entries). **Video
memory grows:** 4,268 MB at 40 s, 7,982 at 80 s, 10,747 at 160 s, 12,093 at 200 s of a 16 GB card;
the log's image memory is 2,718 MiB at present 1,200. Cause not measured; an earlier code reading
says the image heap never returns a released image's memory before the end. Pipelines: 2,166
graphics and 2,632 compute built by present 1,020, `pipe_ms` 83 s in the last period on worker
threads, 65,527 draws dropped in all (9,209 for an unready pipeline; the other reasons not read).
**The picture (the user's three screenshots; the third is the spot the save loads into):** the sky
right (a sunset with colour, clouds, a horizon, a lens flare); every surface that is not sky black,
with right shapes (a building frame, a slatted wall, branches, a figure); the sun a black disc with a
bright rim; in the first two shots the lower two thirds dark where live17 had them white. The tip
box again: every short lowercase letter is a block (o e a n r s u v c m w) and every tall glyph
draws (capitals, d f h i l t b k p y g): a guess from that split, a region of the glyph atlas is
wrong, since atlases are packed by glyph height. MangoHud: 662 to 1,120 ms a frame.

**The last changes of 2026-11-29 (`6abc36d`, built, not run on the card).** From two agents and one change
by Claude, 132 renderer tests and strict Clippy passing. (1) `TESSERA_DESC_READ=whole|reach|check`, default
`whole` (`descread.rs`): `reach` reads only the parts of the view heap a submission's root-table windows
touch (with the 64-slot margin); an agent's reading of the code: sound for every slot a window names, and
later than today for a slot a shader reaches by a run-time index beyond its window, which `check` counts
as `risk_slots`; it forces `whole` when `TESSERA_ROOT_TABLE_ADDRESS=0`. (2) Video memory in live18, an
agent's table from the samples and log: +8,943 from 4 s to 205 s, of which images explain 29 %; from 80 s
to 205 s +4,307 with images +62 MiB; `gtt_used` flat near 4.4 GB (the pool is committed up front). Its
best fit, a guess: command buffers. Sourced: one is allocated per recording and two or three per
submission and none was ever freed (no `free_command_buffers` in the crate; the pool was only reset);
measured fit: 94 to 104 KiB of video memory per command buffer in four intervals; 44,067 recordings by
present 1,080. Claude added the free after the fence (`submit.rs`). (3) Image memory: `image_heap.rs`
keeps free ranges per 256 MiB block and reuses them; the old counter was cumulative. (4) The
`tessera-mem:` line now ends with per-process video memory, image, host buffer, command buffer, pipeline
and kept-shader counts.

**Live run 19 (2026-11-29 17:38, the user's word): the command buffers were the video memory growth, and
the intro is faster.** `RUN=live19 MAX_PRESENTS=1100 PRESENT_EVERY=60 TESSERA_DESC_READ=check`, built from
`6abc36d` (first run on the card of the command buffer free, image reuse and the check mode), log
`poc/runlive19-tessera-173829.log`, samples `poc/mem-live19-*.tsv`; reached the limit at about 110 s
(live18: 198 s) and was ended through the Wine server; kernel log 13 before and after; no device loss;
the user saw no new fault in the picture (the same skyline loading scene as live18, the same blocked letters).
**Video memory (card-wide, the sampler), live18 against live19:** 60 s 7,229 / 5,708; 80 s 7,981 /
5,700; 100 s 8,773 / 5,701; 120 s 9,530 / 5,702. Flat in the world. The memory line at present 1,200:
`cbs_freed=43076`, `cbs_made_min=42323`, `proc_vram_mib=2821`, `img_block_mib=2560`, `img_live_mib=2505`,
`img_reuses=228`, `host_buf_mib=152`, `pipelines_live=1599`, `spirv_kept_mib=403`. **Private memory:**
3,415 MiB at 60 s, 3,704 at 120 s: 4.8 MiB a second over that minute (live18: 13). **The intro:** 25.8 to
27.2 presents a second (19 to 20 in every earlier run). The user saw a much smoother intro. The period at
present 241: 2,268 ms for 60 presents, descriptors 13 ms (155 in live16), record 13 (37), `post_ms` 1.4,
copy stage 1,320 and fence 218 unchanged. Which of the three changes gave how much is not separated,
and live16 had the probe on. **The world, period at present 1,021** (40 executes and 12,521 draws a
present, close to live18's period at 901 with 42 and 12,443): 608 ms a present (794 there); copy stage
391 (452); `post_ms` 1.6 (115); descriptors 97; fence 64; record 42. By site: `desc_heap` 187 ms a
present, `desc_buffer` 110, `root_srv` 87. **The reach check is not conclusive.** At 1,021:
`parts=1421504 parts_read=18515` (the bounded read would read 77 times fewer parts), `miss_slots=0` (zero
by construction), `out_slots=11730756 risk_slots=11711650`, `late=1792` of which `late_4_up=1592`,
`stale_end=8289` of `out_parts=11416`. `risk_slots` nearly equals `out_slots`, which by the agent's
rule would kill the idea; but the measure counts a slot as at risk when the CUMULATIVE reach holds it,
and that set never resets, so after a few hundred presents it holds nearly every slot: the proxy cannot
tell a slot a later draw indexes at run time from one the title rewrote for a table it has not used
yet. Most changed parts outside the reach are not reached before the present ends (8,289 of 11,416).
Only a picture comparison with `reach` on settles it.

**The world's three picture faults, from a second model's read (2026-11-29; it cannot see pictures; the
fork citations marked * re-read by Claude).** *F2, white or black surfaces:* the fork's authors name the
cause in their own comments: small results the title's CPU reads back from the GPU, the exposure
metering. `victory-linux-nvidia` `victory-gpu/src/wc.rs:14` "small results the title reads back
(exposure) came back stale and cutscenes went near black"; `host.rs:4215` "the exposure metering's two
small float targets, every frame"; `capture.rs:634` "the 1x1 luminance and exposure targets"; `land.rs`
lands GPU writes back into title memory. Tessera's live path never returns GPU results to title memory
(this file, "What does not work"), and the replay's first frame lacks the history: the same fault from
two causes, by its ranking. Not re-checked: `research/26` section 3 names a 1x1 RGBA32F target read
before its first write by 33 nodes. Cheapest test: the three-frame card run of `research/26` section 6
(no game). *F3, the sky and probes:* `resource.rs:1445-1451`: the title packs light as R9G9B9E5 into
R32_UINT textures with compute shaders and samples them through views placed at the textures' addresses;
when the host kept two textures "everything read through such a view was black". Tessera applies a
placed alias (`descriptors.rs` 757-764, `objects.rs` 721-734) that was validated only in the replay.
This may also be why every lit surface is black. Test: a world run with the draw log, whose placed-view
line prints the alias. *F1, the letters:* a 1024x1024 format 28 texture with sampled flags is created
just before the world (log line 17069, checked); the world charges 462 textures (0.67 of 3 GiB) against
a 16 MiB refresh budget a present, so by its arithmetic one texture waits about 43 presents for its
turn, and before the world 16 textures gave a round trip of 2.5 presents, where text drew right. First
candidate: the glyph atlas is shown stale; test: one world run with `TESSERA_TEX_REFRESH_MB=64`. Also
from its read of live17's log: of 35,534 draws dropped in the first world presents, 20,098 were not
pipeline waits and had no address line, which fits one path only, a `DispatchX` whose pipeline could
not be resolved (`lists.rs` 1693-1701, not re-checked); drop reasons are printed only for the first
three presents (`live.rs`), a gap to close with one log line.

**Live run 20 (2026-11-29 18:31, the user's word): the bounded descriptor read cuts `desc_heap` from 187 to
2.8 ms a present, and the world present from 608 to 442 ms (one run each).** `RUN=live20 MAX_PRESENTS=1100
PRESENT_EVERY=60 TESSERA_DESC_READ=reach`, built from `ebaeaa0` (137 renderer
tests, strict Clippy and the policy check clean). Log `poc/runlive20-tessera-183141.log`, samples
`poc/mem-live20-*.tsv`. The window froze at the 1,100-present limit; Claude ended the run through the Wine
server; the kernel count was 13 before and after (the same as live19); exit 137 is that ending, and the one
`exception not rethrown` line is at the log's end as in live19. **The picture:** the user's screenshot of the
loading scene shows what live19 showed (the sky drawn, dark ground, the tip text with blocked letters); the
user reported nothing new as wrong. The world spot was not reached before the limit, so the world's picture
under `reach` has not been seen. **The world, period at present 1,021** (38.5 executes and 12,543 draws a
present; live19's period at 1,021: 40 and 12,521), live19 / live20, ms a present: wall 608 / 442 (MangoHud
on the screenshot: 438.5 ms, 2 fps); copy stage 391 / 251; `desc_heap` 187 / 2.8; `desc_buffer` 110 / 146;
`root_srv` 87 / 94; descriptors 97 / 83; fence 64 / 49; record 42 / 44. Every sync was bounded
(`bounded=2251 whole=0`); `changed_out=0`. **New from the drop line:** entering the world (period at 961)
8,563 of 14,185 dropped graphics draws had no mesh shader; at 1,021 the drops were 15,420 indirect topology
of 16,032. **Memory:** private 3,498 MiB at the end; the sampler's private-anon slope over the last half 3.0
MiB a second. **Not yet shown:** that `reach` is right at the saved checkpoint (one skyline picture is the evidence);
one world period only. Next, in the order agreed with the user: (2) feed the replay's compute passes real
inputs and time the frame (the GPU ceiling, roadmap M3 gate: 64 to 70 ms with incomplete inputs), (3) a
null-renderer run with the pool bridge on (`research/33` section 4), (4) the pooled-view split of the copy stage.

**Card run r27, the three recorded frames (2026-11-29 about 19:00, the user's word): GPU time 66.0, 66.8 and
137.4 ms a frame (one run).** `TESSERA_DATA_DIR="<work>/tessera-data" target/release/tessera-replay
<trace>` (no `--frame1`, default 6 GiB budget, release build of `9fac4c3`), output `tessera-data/r27-3frames.txt`;
exit 0; kernel count 13 before and after. The figure is the replay's `gpu busy` (sum of end minus start stamps of
each submission). About 9,120 draws and dispatches issued and 262 dropped in each frame; 0 textures refused over
the budget; the clamp emptied no command. Frame 2, which has frame 1's results as history, costs the same as
frame 1. Frame 3 doubles from two submissions: 77 (2,262 draws) 37.1 ms where its peers in frames 1 and 2 took
6.5 and 5.2, and 81 (1,085 draws, the heavy compute submission) 58.7 ms where its peers took 23.0 and 23.5.
Frame 3 did more work, not the same work slower: the clamp's work units (stderr, one block per submission)
are 494,812,608 in submission 77 against 2,067,174 and 2,107,980 in its peers 12 and 43, and 212,276,115 in 81
against 11,672,012 and 11,631,032 in 19 and 47, with about the same number of indirect records. The indirect
arguments of frame 3 asked for 18 to 240 times more groups or vertices; none was out of the clamp's range. Whether
that is the title's intent or arguments built on wrong inputs (history, zero t254/u253) is not known; a guess is
the second. Frame 3's time is therefore not used as the title's cost. The 6 GiB budget charged 3.00 GiB and
refused 0 (the two-tier budget keeps half for named slots, `descriptors.rs` 163), so null textures do not explain
the 66 ms. Submissions 11, 35 and 66 hold 358 draws and dispatches each and cost 7.2 to 7.5 ms; whether they are
the 358 builder dispatches that read the zero t254/u253 (research/10) is not checked. **Against the M3 gate (`roadmap.md`):** every frame is over the 40 ms line, so by the gate's
wording the gate fails at this recorded scene and these settings, and the user decides. Caveats: the reserved
buffers t254/u253 are still zeros; the clamp is about 7 ms of the replay's own; the live world draws about 12,500
a present against 7,549 here. Split of frame 1 by class (research/18, breakdown mode): compute about 46 ms, graphics 12,
the clamp 7. A guess, not checked and not sourced: if the console's GPU is not faster than this card, the
title's own work fits in 33 ms on it, so 66 ms here would be mostly the cost of our translated shaders or of
work done wrongly, which can be fixed, not a limit of the card.

**Card runs r28 to r30 (2026-11-29 evening, approved by the user): video memory for the title's pages saves
13 ms of frame 1's GPU time; video memory for the descriptor buffers saves nothing (one run each).** Frame 1,
`--frame1`, `gpu busy`, kernel count 13 throughout: class S (r27, the default) 66.0 ms; `--class v --pool-v-gib 5`
(r28; pool pages S 37,097 V 22,573: heaps and texture memory stay in S) 52.8 ms, every heavy submission faster
(19: 23.0 to 19.6; 15: 5.5 to 3.6; 12: 6.5 to 5.0; 11: 7.2 to 5.6); `TESSERA_DESC_BUF_VRAM=1` (new, off by
default, `device.rs`: the resource and sampler descriptor buffers in memory type 4, device local and mappable,
instead of type 2, system memory) 68.3 ms with class S (r29) and 53.4 ms with class V (r30). The gate's third
question ("does class S hurt draws?") is answered: yes, by about a fifth of the frame. `--class v` was written
on 2026-11-28 and untested until r28; the live path always uses class S (`live.rs` 484, `v_bytes: 0`). Not
known: what the remaining 53 ms are; the breakdown mode with class V is the next measure.

**r31 (breakdown mode, frame 1, class V; one run): compute 35.4 ms in 2,238 segments, graphics 10.5 in 162, the
clamp 6.5 in 1,739, outside segments 6.3, all segments 53.9.** The largest segment is submission 19, recording 5,
pass 44: two dispatches of 28,800 groups (pipelines `c73a`, `c760`) 8.0 ms (8.7 in class S, research/18); the next
is 1.4 ms. Output `tessera-data/r31-breakdown-v.txt`. An agent is adding `TESSERA_PIPE_STATS` (the driver's
statistics of the compiled shaders: registers, spills, occupancy) so that this segment can be read as code or work.
**Class V in the live path, scoped (code read, not built):** live pages are made by the copy stage
(`world.rs` 15-30) and the CPU reads pool pages through `World::read` for descriptor heaps, textures and index
buffers of rewritten topologies (`world.rs` 1042-1060). Those pages must stay in class S (in class V a heap compare
took 9.2 ms against 0.013, decision D8); every other page can be class V. The replay knows the CPU-read ranges
before the pool is made (`scan.cpu_ranges`, `replay.rs` 326); the live path does not, so it needs the ranges
declared when a heap or a texture is created, before its pages are first staged, and a rule for a page staged
before its range is known (migrate it, or leave it in S).

**r32 (frame 1, class V, `TESSERA_PIPE_STATS=c73a,c760,c761,c758,c766,c9d1`; one run, `gpu busy` 53.4 ms, kernel 13):
the compiled shaders of the 8 ms segment.** RADV's statistics, `tessera-data/r32-pipestats.txt`: `c760` 11,521
instructions (VALU 6,995, SALU 2,440, SMEM 392, VMEM 445, branches 564), 96 VGPRs, no spills, 10 subgroups a SIMD,
wave32; `c73a` 1,970 instructions, 64 VGPRs, wave64. For scale: `c766` 10,402 instructions and 112 spilled SGPRs,
`c9d1` 4,841 and 114 spilled SGPRs, 160 VGPRs, 6 subgroups a SIMD (pre-scheduling SGPRs 221). Not known: how many
instructions the console's own GFX10 code of these shaders has; that ratio says whether the translation
inflates them (next measure, CPU only).

**Live run 21 (2026-11-29 19:13, the user's word): once-per-present staging for `desc_buffer` and `root_srv` takes the
world present from 442 to 330 ms, and the user saw flashing at times (one run).** `RUN=live21 MAX_PRESENTS=1300
PRESENT_EVERY=60 TESSERA_DESC_READ=reach TESSERA_STAGE_PER=present TESSERA_STAGE_PER_PRESENT_SITES=desc_buffer,root_srv`,
built from `cddaa78`; log `poc/runlive21-tessera-191346.log`; the log confirms `copy stage once per present for:
desc_buffer,root_srv`; the cap froze the window at present 1,300; Claude ended the run through the Wine server; kernel
count 13 before and after. **World period at present 961** (38.8 executes and 12,131 draws a present; live20's at 1,021:
38.5 and 12,543), ms a present, live20 / live21: wall 442 / 330; copy stage 251 / 153; `desc_buffer` 146 / 78 (slots read
1,220,394 / 562,729 per period); `root_srv` 94 / 64; `desc_heap` 2.8 / 2.9; descriptors 83 / 74; record 44 / 41; fence
49 / 48. The projection (about 110 ms from live20's re-read counts) matched. Lighter periods: 929 draws a present at 65 ms
(present 1,141), 7,309 at 272 ms (1,201). **The picture:** the user reached the save's spot for the first time with the
bounded heap read: the sky, the sun with its lens flare, a railing and the HUD money values are drawn, the digits right;
the ground and lit surfaces black as before. **The user saw occasional flashing.** Not attributed: live20 never
reached this spot, so there is no control there; the switch's own risk from live20's counters is about 16 stale pages a
present. Next: live22, the same without `TESSERA_STAGE_PER` (the control at the same spot); if only live21 flashes,
then one site at a time. `TESSERA_STAGE_PER` stays off by default until then.

**Live run 22 (2026-11-29 19:26, the user's word): the control. Without `TESSERA_STAGE_PER` the world present is 444 ms
and the flashing is there too (one run).** `RUN=live22 MAX_PRESENTS=1300 PRESENT_EVERY=60 TESSERA_DESC_READ=reach`, the
same build as live21, the new MangoHud set (`8939828`); log `poc/runlive22-tessera-192608.log`; kernel 13 before and
after; ended at the cap. World period at present 961: 38.7 executes and 12,572 draws a present, wall 444 ms (live20 442,
live21 330), `desc_buffer` 153, `root_srv` 92. **In both runs, the user saw irregular flashes turn black surfaces white
and cloud outlines bluish for about a second.** So once-per-present staging is not its cause
(one run each). A guess, not measured: a wrong exposure value for a frame (the title reads exposure back from the GPU,
and tessera never returns GPU results to title memory; fault F2 above). **Defaults changed:** `tools/run-tessera-live.sh`
now exports `TESSERA_DESC_READ=reach`, `TESSERA_STAGE_PER=present` and `TESSERA_STAGE_PER_PRESENT_SITES=desc_buffer,root_srv`
unless set. **MangoHud:** the per-frame CSV (`poc/mangohud/victory_*.csv`) is complete after the Wine-server ending
(1,300 rows for 1,300 presents); the `exec=` line did not show, and `custom_text=tessera` is now placed before it as the
docs pair them (not yet seen working).

**Run pool1 (2026-11-29 19:30, the user's word): the shared pool runs inside the title for the first time; the title
reaches the world with 3.5 GB of its memory on pool pages; the bridge's copy check fails on every page.** Null renderer,
`RUN=pool1 POOL_XMEM=1 TESSERA_POOL_S_GIB=7 TESSERA_POOL_NATIVE='Z:\...\tessera_native.so' sh tools/run-tessera-boot.sh`
(research/45); log `poc/runpool1-tessera-193028.log`, samples `poc/mem-pool1-*.tsv`; blind; ended by Claude after about
3.5 minutes with the user's agreement; kernel 13 before and after; no OOM event. **Measured:** `pool made: 7 GiB class S,
mirror 0x100000000 + 0x10000000000`, `backend: unix library` (RADV's sparse dma-buf export works in the title's process,
the open question of research/31 section 5). Counters at present 4,980: `pool_wired=1`, overlays 54,051 pages (batches
54,051, none failed, none destructive), `overlays_failed=302,257` (302,252 `unknown_section`, 5 `outside_mirror`),
`sections=3 sections_failed=1`, bytes on Wine 11.86 GB against 3.54 GB on the pool, `checks=10,710 mismatch_copy=10,710`
with `seeded_zero_pages=10,710` and `seeded_nonzero_pages=0`, `reoverlay_pages=43,341 section_changed=0`, every
`*_on_pool` write counter 0, `pool_bridge_ms=2,707.9` (cumulative, none on the presenting thread). Memory: scope peak
11.8 GB, shmem 6.9 GB at the end, resident 7.65 GB; MemAvailable fell from 21 to 7.5 GB during the run.
**Read from the counters and code:** (1) The title ran on pool pages without a crash (null renderer: the GPU read none
of them). (2) `mismatch_copy == checks` on all-zero pages means the seeding write or the read-back failed for every
page: both go through `WriteProcessMemory` / `ReadProcessMemory` on our own process (`pool_bridge.rs` 1102-1130), and
an all-zero page written and read back right cannot mismatch. Which of the two fails is not separated by the counters.
A guess for why: Wine answers those calls through the kernel's page pinning, which refuses a driver (dma-buf) mapping;
the title's own loads and stores do not pin and work. The pool pages start zero, so the zero pages are right by luck;
a non-zero page would have been left zero. (3) One of three sections could not get a run of pool pages (`alloc_run`
failed, `pool_bridge.rs` 416-433), and its 302,252 views stayed on Wine: 77 % of the bytes. Which section, and whether
7 GiB is too small for it, is not known. **Next:** seed and check with a direct copy at the overlaid address instead
of Write/ReadProcessMemory, split the counter by write and read failure, log which section fails and why, then pool2
with a larger pool.

**Run pool2 (2026-11-29 19:39, the user's word): with the direct copy every check passes, and the title's largest
section cannot get pool pages because a run must fit in one 4 GiB chunk.** Same command as pool1, build `07eebae`
(`TESSERA_POOL_DIRECT_COPY` on by default); log `poc/runpool2-tessera-193939.log`; blind; the user heard the world's
sound cue; ended by Claude at present 4,020; kernel 13 before and after. **Measured** at 4,020: `checks=10,710`,
`mismatch_copy=0` (`copy_write_failed=0 copy_read_failed=0 copy_differs=0`; pool1: 10,710 of 10,710 failed), overlays
54,051, `overlays_failed=287,637` (`unknown_section`), 11.89 GB on Wine against 3.54 GB on the pool, `sections_failed=1`,
`bridge_ms` 2,449.6 cumulative, MemAvailable 7.2 GB in the world (pool1 7.5). The warn line: `section 2204 (99776 pages,
6236 MiB) got no pool run: backend code 0 (Other); ... this bridge holds 14320 pages in runs; shmem_bytes=4294901760`.
**Code:** `MAX_CHUNK_BYTES` is 4 GiB minus one page (`tessera-pool/src/lib.rs` 49), and `alloc_pages` keeps a run inside
one chunk (601-627), so a run is at most 65,535 pages and the 99,776-page section can never get one, whatever the pool's
size. Arithmetic: 7 GiB is 114,688 pages; after the two small sections' 14,320, chunk 0 has 51,215 free and chunk 1
49,153 (100,368 in all). **Next:** a span allocation across chunk boundaries (the bridge overlays page by page, so a
section needs consecutive page numbers, not one driver allocation), after an audit that every user of a run resolves
the chunk per page; then pool3 at 8 GiB. Wrong if `sections_failed` stays above 0 or a page of the big section reads back
wrong.

**Run pool3 (2026-11-29 19:51, the user's word): with runs across chunks every section is on the pool, 15.45 GB of
title memory on pool pages against 194 MB on Wine; the title reaches the world (blind, the user's sound cue); and every
DirectStorage page-list write lands unrepaired on pool pages.** Build: native `a22f133` (spanning runs), Windows side as
pool2; same command, 7 GiB; log `poc/runpool3-tessera-195123.log`; ended by Claude at present 1,800 in the world; kernel
13 before and after; no OOM event. **Measured** at present 1,560: `sections_failed=0`, overlays 213,592 (failed 5, outside
the mirror), bytes on pool 15,454,699,520 and on Wine 193,986,560 (pool2: 3.54 GB and 11.89 GB), `checks=110,486
mismatch_copy=0` (all zero pages), `written_pages_calls=111,131` (5.06 GB) and every one of them on pool pages
(`written_pages_on_pool_calls=111,131`), raw writes on pool pages 47,220, `section_changed=0`, `bridge_ms` 25,728 cumulative
at present 1,800 (12,866 at the first line), 0 on the presenting thread. Memory: scope peak 12.4 GB, shmem 6.3 GB at the
end, MemAvailable 5.1 GB in the world (pool2 7.2). **Read:** the title ran into the world while 5 GB of streamed asset
bytes were written to Wine's section views that the pool pages no longer show; what it read instead (zeros or stale
seeds) is not known without a picture. The DirectStorage repair (remedy A of research/34 section 1.4, `copy_written`,
`TESSERA_POOL_PAGES_REPAIR` on by default, plus the `unshown_section_writes` counter) is merged as files, not built and
not committed (`pool_bridge.rs` also holds Codex's uncommitted step-1 edits; the repair's patch applies alone to HEAD).
The bridge costs about 13 s of CPU over the run, none on the presenting thread.

**Run pool4 (2026-11-29 20:00, the user's word): the DirectStorage repair copies every page-list write onto the pool
pages, with no failure, and no section write happens while a page is unshown (one run).** Build: Windows `12920db`
(repair `eafc9e4` and step 1), native as pool3; same command, 7 GiB; log `poc/runpool4-tessera-200048.log`; blind; the
user heard the world cue; ended by Claude at present 1,320; kernel 13 before and after. **Measured** (cumulative at
1,320 unless said): `pages_repair=1`, `pages_written_copied_bytes=4,626,620,416`, `pages_written_copy_failed=0`,
`unshown_section_writes=0`; at 1,140: page-list writes 79,700 calls and 3,699,220,480 bytes, all on pool pages and all
copied (calls and bytes equal); `sections_failed=0`, 15.34 GB on the pool, 194 MB on Wine, `mismatch_copy=0`;
`bridge_ms` 28,607 cumulative, none on the presenting thread; MemAvailable 5.35 GB in the world. **Read:** the
facade's `MapViewOfFile` of the HLE's section handle works under Wine (no copy failed); remedy B of research/34 is not
needed in this stretch (0 unshown writes). The title's memory is now on the pool with its streamed data in place, as
far as counters can tell; the picture through the pool waits for research/48 steps 3 and 4 (Codex).

**Live run 23 (2026-11-29 20:03, the user's word): the descriptor counters split `desc_write`, and their own old-bytes
read made the run four times slower; the user caught three flashes by frame number.** `RUN=live23 MAX_PRESENTS=1300
PRESENT_EVERY=60 TESSERA_DESC_COUNTERS=1` (the defaults on), built from `0e0a85c`; log `poc/runlive23-tessera-200317.log`,
pictures `tessera-data/live-live23-200317/`, MangoHud CSV `poc/mangohud/victory_2026-11-29_20-03-19.csv`; ended on the
user's word; kernel 13. **Times do not count:** world period at 961: 1,178 ms a present (live21 330), `desc_write`
53,654 ms per 60 presents (live20 4,520). Inference: the `TESSERA_DESC_COUNTERS` copy of each slot's old 64 bytes out of
host memory type 2 before every write (7.85M a period) costs about 6 us each; clocks and hash sets about 1.6 s. Do not
run `TESSERA_DESC_COUNTERS=1` again as built. **The split** (period at 961): `vkGetDescriptorEXT` 250.9 ms buffers
(7,851,795 calls) + 17.9 ms images (507,354); `note_gpu_range` + `ensure_bound` 1,273.8 ms; distinct `ensure_range`
pairs 2,690,299 of 7,851,795 calls (66 % repeats); `desc_same` 6. Against live20's 4,520 ms, about 64 % of `desc_write`
is neither the driver nor the bookkeeping: record decode, lookups and the slot loop. A descriptor-bytes cache would
save little; a CPU profile of `DescriptorMirror::sync` is next. **The flashes:** the user saw flashes at MangoHud frames
1,138, 1,260 and 1,279 (photo at 1,138: the sky blown white, dark areas crushed, the flare exaggerated, like an image
shown without tonemapping; 1,143 normal). Saving a picture stalls the CSV row two before the saved present (rows 1,138:
1,011 ms and 1,258: 984 ms against about 750), so file and frame numbers agree within about two. The saved
`present-001260` is a normal sunset, as is `001140`; `present-001080` is all black in live22 and live23. A guess: the
rendered image is right while the window flashes, so the fault is between our image and the window (a wrong source
image in the window copy, or beyond it). Test: a per-present log line with the image the presenter copied and a cheap
brightness value.

**Live run 24 (2026-11-29 20:18, the user's word): the flashes are in the image we hand the window, one present each,
nearly all on one of the title's two buffers; clamp option (b) has nothing to move (one run).** `RUN=live24
MAX_PRESENTS=1300 PRESENT_EVERY=60 TESSERA_LIVE_PRESENT_TRACE=1`, built from `8402428`; log
`poc/runlive24-tessera-201823.log`; ended on the user's word; kernel 13. **Measured** (`tessera-present:` lines; the HUD
frame number is `shown` + 1): the user named frames 1,060, 1,070, 1,170, 1,180, 1,212, 1,226, 1,235, 1,246, 1,256, 1,264,
1,282 and 1,296 ("might not be 100 % accurate"); each is exactly one after a single-present jump of the 16x9-sample
brightness of our composite image: shown 1,059 0.285, 1,069 0.268, 1,169 0.359, 1,179 0.769, 1,211 0.660, 1,225 0.731,
1,234 0.738, 1,245 0.749, 1,255 0.757, 1,263 0.752, 1,281 0.756, 1,295 0.376, against 0.21 to 0.30 for the presents
around them; two more jumps the user did not name (1,185 0.504, 1,197 0.523). 11 of the 12 named are on `src=0x500040d`,
one (1,234) on `0x500040e`. Presents 1,090 to 1,142 are black (0.0000), a fade. **Retracted:** the live23 guess that the
rendered image is right and the window path flashes; the flash is in our image. A guess now: one present in about every
10 to 15 is tonemapped with a wrong (too high) exposure, and something tied to one of the two presented buffers selects
which (a per-buffer history or exposure target); this fits fault F2 (GPU results never return to title memory) but is not
shown. **Clamp:** `tessera-clamp:` at 1,201: 90,152 batches, 429,765 commands, `outside=0`, `overlap=429,765`,
`count_unchecked=0`: by this classification option (b) of research/43 moves nothing. **Times:** world periods 326 and 339 ms
a present at 10,913 and 13,665 draws, as live21; `present_ms` 33 to 39 per period (the trace costs nothing visible).

**Live run livepool1 (2026-11-29 20:22, the user's word): the first live run on the shared pool draws the world black;
nothing crashes (one run).** `RUN=livepool1 MAX_PRESENTS=1300 PRESENT_EVERY=60 POOL_XMEM=1 TESSERA_LIVE_PRESENT_TRACE=1`,
built from `8402428` (research/48 steps 1, 3, 4); log `poc/runlivepool1-tessera-202225.log`; ended on the user's word;
kernel 13 before and after. **Measured:** `pool made: 7 GiB class S, mirror 0x10000 + 0x100ffff0000` (step 1's full
range); bytes on the pool 15.47 GB, on Wine 194 MB, `sections_failed=0`, `mismatch_copy=0`, `pages_written_copy_failed=0`.
The user's screenshots: the 2D tips and the health bars draw, the world is black; trace brightness 0.011 at the spot
(live24 0.21 to 0.30). World periods (not comparable, the picture is wrong): present 1,141: 66 executes and 7,957
draws a present, 189 ms a present, copy stage 62.6 ms; drops 14,135 of 14,443 are `indirect_topology_17`.
`desc_buffer`: 338,149 slots read, 323,703 "changed" (96 %; live24 about 1 %). `tessera-mem:` at 2,100:
`pool_pages_s=592`. **A guess, not checked:** pooled pages are never bound in the sparse mirror for the GPU (the backend
reported `mapped_slots=0` in the boot runs; step 4 binds only copy-only slots), so draws read zeros; and pooled slots
give no "unchanged" stamp, so every compare counts as changed (research/48 predicted the unknown stamp).
**Retracted (code read by an agent, 2026-11-29):** pooled pages do have a GPU bind path in shared mode (`World::bind_range`
-> `Pool::gpu_view_shared` -> `Mirror::ensure`, world.rs 1549-1562, tessera-pool lib.rs 922-967; flushed before submit,
submit.rs 520-524); base and offsets agree (world.rs 596-599, 1571). Candidates, none shown: (A) in shared mode an unmap or
forget queues a null bind (mirror.rs 185 ignores `skip_unbinds`) and a remap queues none, so a range reached only through
unchanged descriptors or pointers in buffers reads zeros until named again; (E) GPU writes now reach title memory, so a
wrong exposure or constant value written back could darken the whole frame; (D) cached class S memory and coherency.
**The 96 % "changed" is the copy stage, not the heap:** every pool epoch change calls `SeenTable::mappings_changed`
(world.rs 745, staged.rs 92, 210-213), so every Wine-backed slot re-reads as changed: at present 1,141 `copy_read=537,579
copy_changed=502,089 copy_bytes=2,392,129,536 copy_ms=3,754.8` of 11,364 ms wall.

**Live run 25 (2026-11-29 20:35, the user's word): with GPU read-backs landed in title memory, the picture alternates
every present between bright and black, and the landed exposure values match the brightness exactly (one run).**
`RUN=live25 MAX_PRESENTS=1300 PRESENT_EVERY=60 TESSERA_LIVE_READBACK=1 TESSERA_LIVE_PRESENT_TRACE=1`, built from
`e2385d4`; log `poc/runlive25-tessera-203544.log`; ended on the user's word; kernel 13. **Measured:**
`tessera-readback:` at 961: 1,907 copies landed, 9.0 MB, 0 failed, 48 over the 64 KiB cap, 9.0 ms per 60 presents.
In the world (shown 1,038-1,061, every present): buffer `0x500040e` brightness 0.34-0.38 with `rb=` (the last small
landed read-back) about `0.0000017, 0.08, 1.2, 0`; buffer `0x500040d` brightness 0.010 with `rb=0.000001, 0.000001,
0.000001, 0`. The user saw black frames alternate with the other image. **Read:** the title's exposure follows the GPU
results we now return; the result computed on `…40d` frames is the floor value, so those presents go black; in live24 (no read-back)
the title mostly ran on stale values and only now and then took a bad one, which were the flashes (11 of 12 on
`…40d`). A guess: on `…40d` frames the exposure pass reads an empty input (the previous exposure or the average
luminance written in the other buffer's frame; history or placed-view sharing, faults F2/F3). Next: a card run of the
replay watching the exposure pass's inputs per frame (research/26 tooling), or a live draw log over two presents.

**Live run livepool2 (2026-11-29 20:38, the user's word): binds are not the pool's black world; the picture goes dark
for good at world entry (one run).** `RUN=livepool2 MAX_PRESENTS=1300 PRESENT_EVERY=60 POOL_XMEM=1
TESSERA_POOL_KEEP_BINDS=1 TESSERA_LIVE_PRESENT_TRACE=1`, built from `e2385d4` (counters `05fbea2`); log
`poc/runlivepool2-tessera-203825.log`; ended on the user's word; kernel 13. **Measured** (`tessera-pool:`): period at 901
`views=3,784,018 unbound_at_use=4,075 ensured=11,162 unbinds_of_bound=2 remaps_after_bind=35 skipped_unbinds=90`; at
1,081 `views=3,645,128 unbound_at_use=29 unbinds_of_bound=1`. Candidate A (binds lost across remaps) is ruled out: almost
no bound slot is ever unbound. Brightness (trace): until present 921 the picture is bright with single dark presents
(fades and isolated dark presents, now mostly on `…40e`); **from present 922 on every present reads 0.0000** (the user's
screenshot at the skyline, frame 961: black with the 2D tip). **A guess:** on the pool, GPU results reach title memory
by design, as `TESSERA_LIVE_READBACK=1` did in live25, so the title's exposure takes the GPU's values; the pass's empty
input on one buffer (live25) plus exposure feeding on the previous frame's exposure would let a floor value persist,
dark for good. One cause would then explain the flashes (live24), the strobing (live25) and the pool's black world.
**Next:** find the empty input of the exposure pass (replay card run with research/26's flow tools, or a live draw log
over two presents).

**Live run 26 and the first live CPU profile (2026-11-29 20:50, the user's word).** `RUN=live26` with the defaults,
built from `3de2f67`; at the save's spot Claude attached `perf record -e cycles:u -g -p <pid> -- sleep 20` (allowed after
the user set `kernel.perf_event_paranoid=1` until reboot); data `tessera-data/perf-live.data`; ended on the user's word;
kernel 13. The window froze at the cap on an over-exposed present (frame 1,299). **Measured** (samples of all threads):
`title-main` 63 %, `tessera-live` 32 %. Inside `tessera-live` (shares of that thread): `buffer_descriptor` own code
13 %; `readhash::hash_avx2` (copy-stage hashing) 11 %; `Mirror::ensure` + `Pool::ensure_locked` 10 %; SipHash of
`ObjectId`/`u64` map keys about 7 %; libc about 14 %; RADV about 5 %; `getenv` about 2 % (`TESSERA_ADDRS` and
`TESSERA_DUMP_SPV` read in `prepare`/`push` on every draw). Done from it: `75d6a7f` reads those two once; `1fa45d3`
hashes the object, heap and address maps with a cheap integer mixer (`fasthash.rs`). Not yet tried:
`TESSERA_DESC_ENSURE_DEDUP=1` (live23: 66 % of `ensure_range` calls repeat in a sync; they are the bind checks above).
The frame-1 replay is not a stand-in for the live descriptor cost: under perf its "descriptors" phase is one-time shader
analysis (`victory_shader::structure::Bools`, `Lower::descriptor_data`), and the sync itself is under 0.1 % (r33).

**Live run 27 (2026-11-29 about 21:00, the user's word): the two profile cuts (`75d6a7f` getenv, `1fa45d3` hasher) lower
record by 5 to 9 ms a present and leave the wall where it was (one run).** `RUN=live27`, defaults, built from `1fa45d3`;
ended at the user's request; kernel 13. World periods, ms a present (draws a present): live27 at 961 (13,544):
wall 338, copy 146, desc 83, record 37, fence 56; at 1,081 and 1,141 (8,188, 8,288): wall 274, 275, record 27, 26.
Controls: live24 (13,665) 339 / record 46, (7,855-8,175) 263-270 / record 30-31; live26 (13,293) 337 / record 46,
(8,083) 276 / record 32. Descriptors unchanged (83 against 80-83): the hasher's 7 % of profile samples did not become
wall time. Read: what sets the present's pace is not the sum of these CPU steps alone; a step's CPU saving is absorbed
(copy and fence a few ms higher, within one run's noise). Next to try: `TESSERA_DESC_ENSURE_DEDUP=1` (built).

**Live run 28 (2026-11-29 21:08, the user's word): the exposure history ping-pong is written with consistent values on
both parities when no read-back is on (one run).** `RUN=live28 MAX_PRESENTS=1300 PRESENT_EVERY=60
TESSERA_LIVE_DRAWLOG=1200:1204 TESSERA_LIVE_DRAWLOG_MATCH='1x1 flags' TESSERA_LIVE_PRESENT_TRACE=1` (filter `e1ff2a7`);
log `poc/runlive28-tessera-210759.log`; ended on the user's word; kernel 13. **Measured:** the exposure draw is pipeline
`0x800de1e`; it renders into `#dd77` at presents 1,200 and 1,202 and `#dd76` at 1,201 and 1,203 (the trace's
ping-pong); `TARGET content` of the four: one distinct value each, commonest `4b0000ff`, `480000ff`, `460000ff`,
`440000ff` in present order (both targets written, the value easing down; how the summary maps to the float is not
checked); `table1` alternates `0x7cfac20` / `0x86fac20` (two descriptor sets, one per parity). **Not shown:** what the
"previous exposure" SRV resolves to: the draw line carries no per-slot results for this draw. **Read:** without read-back
the history looks healthy; in live25 the bad value was the landed 16-byte average-luminance result (`rb=0.000001`),
so the fault is likely in the luminance compute passes (`c5a1`/`c5b6` in the trace) or their read-back on one parity,
not in the history draw. **Next:** print per-slot resolutions for the compute passes writing the small RGBA32F targets
and for the read-back copies over two presents with `TESSERA_LIVE_READBACK=1` (needs a draw-log change).

**Corrections (2026-11-29 about 21:40, code read by an agent).** (1) research/51's ordering guess is not supported: every
title-visible completion (queue `Signal` fences, per-Execute bottom-of-pipe stores) is applied by the shim's pump after
`publish`, which comes after `readback::land` (submit.rs 601-627, live.rs 636 and 798-811, queue.rs 187-192, 349-364,
679-683, completion.rs 52-74); only the release at submit (submit.rs 604) precedes landing, and it matters only if the title
reads without a fence. (2) live25's "the landed exposure values match the brightness" is weaker than written: `rb=` is the
first 16 bytes of the LAST landed range of 16 to 1,024 bytes in the present (readback.rs 125-156), not the exposure copy
(all six exposure copies have 256-byte footprints, research/50). If the floor value was the exposure copy, it was already
in the GPU result at landing. Also found: failed Executes publish without landing (live.rs 937-944); `MAX_RANGES=256` and
the 64 KiB cap drop ranges (48 capped per 60 presents in live25); the texture-to-buffer copy path does not call
`note_renderer_write` (lists.rs ~2680-2711); pool pages require no HOST_COHERENT memory type and no host barrier or
invalidate exists (tessera-pool lib.rs 409-411, submit.rs 548-558). **Next:** log, per present, the landed exposure ranges
by address (the six from research/50's pattern) with their first 16 bytes and `executes_failed`; or a GPU-side probe ring
of the two luminance results (research/51) to tell a bad GPU result from a bad landing.

### The big picture

**Sourced (research/48 steps 3 and 4, on top of `12920db`).** The shared renderer routes each
64 KiB slot through the pool's CPU mapping table. Pooled slots use plain loads and skip staging.
Wine-backed slots keep the copy stage and use GPU-only binds at the same offsets in the mirror.
The fake title source and memfd-backed pool tests cover mixed reads, a remap within a present,
an unchanged Wine mapping, and removal of stale bindings at holes. CPU verification is pending the
user's confirmation to start Cargo. Live behavior, card readback, seeded publication, and
capture-through-retirement ordering remain unverified here.

- **Goal:** the title playable at 30 frames a second on this machine (RX 6800, RADV). The user set CPU and memory
  cost first, picture second (see the agreements above), then on 2026-11-29 asked for the UI sooner.
- **Where tessera is:** the offline replay of a recorded gameplay frame gives a real final image with a correct
  HUD (`research/26` section 10). The live title **draws its first screen** since the 2D fixes (live9: content in
  the presented image and the intermediate, the user saw the window flicker with content; what it shows awaits
  the user's reading of the pictures) and runs the intro at about **23 presents a second** while GPU work is on;
  gameplay is about **1.6 to 4.2 presents a second** (236 to 637 ms a present, run 8). With the
  null renderer the CPU side reaches the 30 limiter (last night).
- **What decides it:** the live path copies title memory to the renderer (the "copy stage") and syncs descriptors
  on every submission, about 39 a present in gameplay. Today's cuts took a gameplay present from about 1,170 ms to
  240 to 640 ms without changing the design. The rest of the copy stage is reads that are each needed under this
  design. Getting to 33 ms needs either knowing what the title wrote without reading it, or not copying at all.
- **A fork does "not copying at all" live:** VIctory-xmem maps the GPU driver's memory at the title's addresses
  through a Mesa patch (`research/39`). It was built and run twice here: the patch works on this card through the
  first screens with no GPU fault, the first screen is drawn correctly, and both runs died in the same crash in
  vkd3d-proton before gameplay. No gameplay rate from it on this machine.
- **Decided by the user (2026-11-29, about 13:20): tessera is the line of work. The other forks are cloned to be
  read, so that their code can move tessera forward; they are not to be run or adopted unless the community
  settles on one.** The decision rules out further fork runs and work on their crashes. The two runs of
  `research/39` stand as a record.

### What changed today, in order (all committed; each is behind a switch)

| Commit | What is now true | Switch (default) | Measured? |
|---|---|---|---|
| `681b563` | The render-target subobject is read as eight formats then the count (it was count first: every format shifted one slot, zero write masks) | `TESSERA_RT_COUNT_FIRST=1` restores (fixed) | card runs 6, 7: 30 of 83 flat targets fill |
| `61b61ce` | A declared input layout becomes Vulkan vertex attributes (every pipeline had an empty vertex input) | `TESSERA_NO_VERTEX_INPUT=1` restores (fixed) | card run 8: UI image, composite and final image have content |
| `c471ebd` | The live shim writes input elements in the recorder's order (it wrote `name_len` last, so live layouts decoded to garbage); console topologies 6, 17, 18, 19, 20 are drawn | `TESSERA_NO_TOPOLOGY_REWRITE=1` restores (fixed) | live run 5: vertex input true, rectangle expanded; picture still empty |
| `b5638f2`, `bd7e8e4` | Live textures are converted again when their memory changes; a released image leaves the refresh list before it is destroyed (run 6 crashed in radv on a destroyed image) | `TESSERA_TEX_REFRESH=0` (on) | runs 4 to 8: video planes refresh; run 7, 8: no crash |
| `daf9841` | A bottom-of-pipe store into a fence value wakes its waiters; `TESSERA_SIGNAL_LOG=1` names who signals the presenting thread's handles | `TESSERA_FENCE_STORE_WAKE=0` (on); log off | `fence_stores=0` in live run 3: the title made no such store there. The signal log has never been run |
| `f762a9e`, `1d89663`, `30eb38a` | `tessera-cost:` and `tessera-stage:` lines per 60 presents: the native side's cost by part and the copy stage by call site, with re-reads within a present | `TESSERA_LIVE_COST_EVERY=0` (60) | every live run since run 3 |
| `5516e65` | The copy stage reads into a page-aligned buffer, resumes after a fault, hashes with AVX2 | `TESSERA_STAGE_RESUME=0`, `TESSERA_STAGE_HASH=scalar` | benchmark 20.5 to 4.1 us a slot; live about 23 to 8 to 10 us |
| `fd2be12` | A root constant view stages at most 64 KiB; root views are counted by kind | `TESSERA_ROOT_CBV_FULL=1` | run 7, 8: the big root view is an SRV (not narrowed) |
| `30eb38a` | Texture refresh is budgeted per present; a staged range costs one lookup; unchanged heap parts skip the descriptor compare | `TESSERA_TEX_REFRESH_PER=submission`, `TESSERA_STAGE_COVER=0`, `TESSERA_DESC_COMPARE_SKIP=0` | run 8: descriptors 396 to 56 ms, refresh 105 to 1.4 ms a present |
| `6b7a68a` | Quiet copy-stage slots can be read less often (a prediction) | `TESSERA_LIVE_COPY_SKIP=1` (off); `_CHECK=1` counts misses | run 3 check: 1,043 misses in 900 presents: **not safe, leave off** |
| `30eb38a` | A slot read earlier in the same present can be served without a second read | `TESSERA_STAGE_PER=present` (off), `TESSERA_STAGE_PER_PRESENT_SITES=...` | run 8 counters: safe for `root_srv`, `desc_buffer`; **not safe for `desc_heap`** (167 changed re-reads a present). Never run switched on |
| `dee2473` | The retail present plane record (`PresentPlanes`) carries the source view rect, the placement base, the color space, the scale filter and the flags; the older `Present` still decodes | new opcode `0x0105`, no switch | proto tests |
| `da3a562` | `PresentX` records the full 72-byte retail plane; the draw log prints each plane's fields at every logged present | `TESSERA_PRESENT_PLANE_PARAMS=0` restores the prefix-only record | shim tests; live values unknown until Gate 1 |
| `4b4cbd2` | A second presented plane composes over the first (the fork's premultiplied rule, each scaled) and a lone plane crops to its source rectangle; destination placement, color space and scale filter are logged, not applied | `TESSERA_PRESENT_SECOND_PLANE=0` (compose off), `TESSERA_PRESENT_PLANE_GEOMETRY=0` (crop off) | the two compose card tests of 2026-11-29; live use unknown |

### The numbers that matter (one run each unless said; blind or black runs do not share a scene)

Gameplay, ms per present on the live thread (`research/38`):

| Run | Draws a present | Wall | Copy stage | Descriptors | Record | Fence |
|---|---:|---:|---:|---:|---:|---:|
| 7 (`fd2be12`) | 12,976 | 1,172 | 514 | 396 | 64 | 34 |
| 8 (`30eb38a`), heavy period | 13,251 | 637 | 330 | 56 | 57 | 34 |
| 8, lighter period | 3,924 | 236 | 120 | 16 | 21 | 11 |

Copy stage by call site in run 8's heavy period, per present: `desc_heap` 169 ms (22,439 slots read, the 608-slot
heap about 37 times), `root_srv` 98 ms (10,882; one buffer SRV of about 172 MB with no length), `desc_buffer` 58 ms,
`tex_refresh` 1.4 ms. Intro (6 draws): 33.3 ms a present, held by the pacing wait, in its first part (run 6).
MangoHud in gameplay (run 7, the user's screenshot): 1 FPS, GPU 4 %, CPU 29 %, RAM 23.4 GiB: the card is idle,
the time is on the one `tessera-live` thread.

### Open issues, by size

**Big**
0. **A GPU page fault on entering the world (live14)**: a shader read of an unmapped address, device lost,
   cause not known. With the index clamp `c7eb35d` live17 drew the world for about 280 s without a
   fault (one run). Keep the kernel-log check on every world run.
1. **The copy stage and descriptor sync per submission** (above). Options, none built: the shared pool (no copy);
   knowing descriptor writes at the source as coasting does by patching the title's store instructions
   (`research/39`); `TESSERA_STAGE_PER=present` for `root_srv` and `desc_buffer` only (about 45 of 330 ms, safe by
   run 8's counters, not yet run switched on).
2. **What the live picture is, and the flicker.** The black window is gone (live9, measured above): the
   presented image and the intermediate hold content and the window showed it (the user saw flicker, then a
   freeze). The user read the screen: no intro, then the first screen's prompts on a flat dark field, then
   black again (see Gate 1 above; the saved pictures at 200 and 300 are flat black). Live10 then drew the intro (above). Live11 drew it clean with `TESSERA_TEX_REFRESH_PER=submission`.
   Open, first: **the empty presented frames (2 of 21 sampled) and the 19 presents a second in the intro**;
   whether the refresh budget causes the band needs a repeat. Then: why it flickered while content was on (a guess: the title's
   two presented buffers `#40d`/`#40e` alternate, or the early motion), and the 1,900 deferred descriptor
   slots (not reached by an executed draw; runtime shader indices remain unknown). The window froze with
   MangoHud at the 300-present limit (16.6 s), while the title ran on into the world: the next run that is
   to show the world needs a higher `MAX_PRESENTS`, which the memory growth (issue 3) limits.
3. **FIXED with the renderer idle (live15): private memory in the world 81.5 to 0.5 MiB a second**, by
   writing constant and placed views into their slots (`9c4baed`). Open: the same with the renderer
   drawing, blocked by item 0. Before the fix: the native view table grew without bound, about 82 MiB a
   second in the world (live12, above). It
   is nearly all of the growth measured with the renderer idle. The cap did not kill live9 (its scope
   peaked at 14G). The fix is open: the shim makes a new table index for every view definition, about
   24,000 a present. What this item said before: Suspects now measured in live9: 29.77 million view definitions made, 625 command lists
   made and 0 freed, 25,450 graphics + 2,689 compute pipeline deserializes counted as unfilled calls, and the
   run continuing 90 s past the GPU limit (the shim kept recording while the native side only counted). Cause
   not attributed to one of these yet.
4. **The white area of the replayed final image** (`research/26` section 10): the lower half and left 40 % clip to
   white. Guess: exposure or bloom history a first frame cannot have. Card run 5 (all three frames) is the test
   and was never run.

**Small**
- `ledger::waits_are_split_by_handle_and_class_on_the_presenting_thread_only` (tessera-shim) fails in about 1 of 3
  parallel test runs and passes alone.
- `cargo clippy -p tessera-shim` on Linux reports `note_region` unused (it is used by Windows-only code); it was
  so before today.
- `tools/build-native.sh` refuses when any shell's command line contains `victory.exe`.
- The fence wake and the signal log (`daf9841`) have had no run that exercises them; which title threads the
  presenting thread waits for with the null renderer (16.9 of 18.6 ms, `research/28` section 22) is still open.
- Indirect draws with topologies 17 to 19 are dropped; a rectangle list whose shader fetches its own vertices
  draws half of each rectangle (`primitive.rs`, marked `// shortcut:`).
- `docs/PROGRESS.md` percentages are a judgement.
- VIctory-xmem crashed at `d3d12core.dll+0xf94f` on its first screens here, 2 of 2 (`research/39`). Not to be
  pursued: the forks are reference reading only.

### Next steps

1. Continue the 2D audit at the open rows in [reference/gpu-audit.md](reference/gpu-audit.md). Preserve
   the compatibility switches and synthetic tests for each finding.
2. A1 and A3. The duplicated name-first input-element writer/decoder still spans the shim, recorder
   and renderer. Preserve historical name-last recordings while moving the layout codec into proto.
   Follow the image-cache release notes in Now for A3.
3. R1 and T3. Use external inputs and report the limits of the historical counts and target data.
4. R4. Record memory model options from the sources in research/31 through 34, 38 and 39 and from
   the fork survey. The user chooses the model.
5. Gate 1 on the user's approval, using the criteria in Now.

### How the runs of today were made

- Card run (no game): the command in `research/26` section 6 with `TESSERA_FLOW_MEASURE=1 TESSERA_FLOW_WATCH=$W`,
  output to `tessera-data/r26-N.txt`; pictures in `tessera-data/frame1/` (copies of runs 6 and 8 in `frame1-r6/`,
  `frame1-r8/`).
- Compose card tests (no game): `cargo test -p tessera-render --lib --offline --locked -- compose::device_tests
  --nocapture`; two tests, both passed 2026-11-29; the kernel log check after printed 0.
- Live run: `RUN=liveN MAX_PRESENTS=6000 PRESENT_EVERY=600 sh tools/run-tessera-live.sh` in the background; read
  `poc/runliveN-tessera-*.log`; end with the Wine server command under "How to run things"; then
  `sh tools/run-summary.sh <log>` (sections "NATIVE COST PER PERIOD" and "COPY STAGE BY CALL SITE"). A 60 s intro
  run: `MAX_PRESENTS=300 PRESENT_EVERY=100 TESSERA_LIVE_DRAWLOG=200:204` (live9: ended by the scope's 24G cap at
  103 s, exit 137).
- Read raw logs with `rtk proxy grep`: on this machine a wrapper rewrites the output of plain `grep`, `git diff`
  and `find`.
- The copy-stage benchmark (CPU only): `TESSERA_BENCH_RUNS=3 cargo test -p tessera-render --lib --release --offline -- --ignored --nocapture bench`.
- VIctory-xmem's commands are recorded in `research/39`; by the user's decision it is not run again.

### Things learned about working here (for any agent)

- `tools/build-windows.sh` and `tools/build-native.sh` write into shared directories under `<work>` that
  the launchers run from, whichever checkout calls them. An agent in a worktree must not run them.
- **Never edit a launcher script while a run of it is going** (2026-11-29, live23). `sh` reads the script from disk as it
  runs; Claude added two lines to `tools/run-tessera-live.sh` during live23, and after the run was ended the shell resumed
  at a shifted offset inside the `systemd-run` command and started the game a second time, without the memory scope
  (launcher output: "line 129: Killed ... wine ... run"). Edit launchers only when no run of them is alive.
- A projection is not a result. Two of today's projections were too optimistic by a factor of two (the copy
  stage per slot; once-per-present). State before each run what result would prove the change wrong.

## What exists and works (measured unless marked)

| Piece | State |
|---|---|
| Offline replay of a recorded gameplay frame on the card | 9,381 of 9,386 draws and dispatches; the final image has the scene, a correct HUD, and a white area over about half of it |
| GPU time of that frame as replayed | 64 to 68 ms in the seven runs of 2026-11-29; compute inputs known to be incomplete |
| The title on tessera with the null backend | boots, loads the save, runs in the world at the 30 limiter |
| Live path with the native backend | reaches gameplay without a crash (runs 7, 8); 1.6 to 4.2 presents/s in gameplay; the first screen has content (live9); no GPU fault |
| Window | the title's own window through xcb; MangoHud |
| Shutdown | self-test exits 0; with the game the run is ended through the Wine server |

## Earlier live path limits, before the shared-pool runs

- The live picture: the prompt screen is right by the user's reading; the intro draws (live10) with a
  displaced band, coarse colours and stutter; nothing past present 300 has been drawn since the 2D fixes. The flicker and the 1,900 deferred slots are open.
- Gameplay costs 236 to 637 ms a present on one thread; the copy stage and descriptor sync are most of it.
- At this point the opt-in bridge in research/33 had yet to run live. The later livepool1 run used the pool and drew the gameplay scene black.
- GPU results never reach title memory; waits, queries and page-mapping copies are ignored in the live path.
- Machine memory reaches 25 of 31 GiB within minutes of a live run.

## How to run things

Replace `<work>` with the local work directory in these commands.

- Build: `sh tools/build-windows.sh victory` (and `shim`), `sh tools/build-native.sh`. Replay tool:
  `export DXIL_SPIRV_DIR="<work>/tools/dxil-spirv-new/build"; cargo build --release -p
  tessera-replay --features tessera-replay/dxil-spirv --offline`. `cargo test --workspace` does NOT work any more
  (vendored Windows-only crates): test crates by name.
- Boot with the null backend: `RUN=<name> DATA=data-tessera-save sh tools/run-tessera-boot.sh`.
- Live: `RUN=<name> DATA=data-tessera-save MAX_PRESENTS=<n> sh tools/run-tessera-live.sh` (options WINDOW=title|own|off,
  HUD=0, INDIRECT=off; default cap 600 presents, after which no GPU work is submitted).
- End a run: `WINEPREFIX="<work>/prefix" "<work>/target-remap/bin/wineserver" -k`.
- `data-tessera-save` is a COPY of the original save folder. The launchers refuse the original folders.
- Replay frame 1: `TESSERA_TEXTURE_BUDGET_GIB=3 target/release/tessera-replay
  "<work>/tessera-traces/20261128-172833/trace-1795876185.tess" --frame1`
  (`TESSERA_DRY=1` for the off-card check; `TESSERA_GPU_BREAKDOWN=<tag>` for per-pass times).
- Logs: `<work>/poc/run*-tessera-*.log`. Working data: `<work>/tessera-data/`.

## Where things are written down

`docs/research/` in order of the day: 07 to 14 the replay and its timer; 15 the plan for the live title; 16, 17
the vendored code and the shim's boot; 18 the GPU time breakdown; 19, 20, 23, 24 the boot crashes (the cause was
the shim rounding texture sizes and allocation totals to 64 KiB where the console layout gives 4 KiB classes);
21 the live link; 22, 27 the window; 25 the first live picture; 26 the black final image (section 8: card runs
R1 to R4); 28 the frame brake (sections 8 to 22: every blind run of the night); 29 the cost of `VirtualQuery` under
Wine; 30 the page-mapping path; 31 to 34 shared memory (design, ABI, bridge, open questions); 35 the second live run.
`docs/architecture.md`, `docs/decisions.md`, `docs/roadmap.md` hold the design; the roadmap's size guesses are
superseded by `docs/research/15` (28 to 31 sessions for the live title).
36 the cost line per period; 37 live runs 3 to 5 and the black window; 38 the copy stage (benchmark, by call site, live
runs 6 to 8, the run 6 crash); 39 the forks VIctory-xmem and coasting and the two baseline runs. The other forks'
write-up of Wine memory-call costs is `<clones>/wine-virtualquery-findings(2).md` (their
measurements).

## Machine notes

- RX 6800 (RADV NAVI21), 16 GiB video memory, 31 GiB RAM, 12 logical CPUs. The card's power level is forced to high.
- `ptrace_scope` 1 and `perf_event_paranoid` 2: no attaching to the game; `perf` on it is untested here; measure
  from inside. Resizable BAR is active (the card's region 0 is 16 GB). `vm.max_map_count` is 1,048,576. System
  Wine is 11.20, Mesa 26.2.5, kernel 7.2.15.
- An experiment left 206 MB at `experiments/wine-window/target` (ignored by git); the user may delete it.
- The old codebase (read-only) is an earlier private VIctory tree. Its notes: `<work>/NOTES.md`.
- Offered to the user and not done: a run of the OLD build with the title told it is a Series S, to see what
  lower resolution buys on this card. (Building other forks for comparison is off: see the agreements.)
- Left on disk by the VIctory-xmem build: `VIctory-xmem/deps` (2.2 GB), `VIctory-xmem/target`, the symlink
  `VIctory-xmem/local`, and `<work>/xmem` (prefix, caches, logs, a save copy). The user may
  delete them.
