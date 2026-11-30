# Progress

Updated 2026-11-29 evening, after live runs 9 to 18 (the intro and the world drawn live). The percentages are Claude's judgement, not
measurements; each item under them says what it rests on: **measured**, **built** (code exists, not run where it
counts), or **not started**. Update the items when their state changes; recompute a bar from its items.

A bar is the share of its items that are done, weighted by the size given in brackets (S = 1, M = 2, L = 4).

## Reference-driven work

| Item | State | Evidence |
|---|---|---|
| R0 | Complete for five local trees | [Fork survey](reference/forks.md) |
| R2/R3, 2D | First audit complete; the presentation rows are implemented, other gaps remain | [2D audit](reference/gpu-audit.md) |
| T1/T2, 2D | CPU coverage for the implemented rows | Synthetic wire and behavior tests named by row. Final CPU suite at `935a742` passed 240 tests across proto, shim and renderer. |
| A1/A3 | Open | The indexed placed payload is shared in proto. Wire consolidation and Vulkan lifetime work remain. |
| R1/T3 | Open | Older logs cap per-slot coverage. Card run 8 has 117 final target rows, including two unconverted. See `STATE.md`. |
| R4 | Open | [Memory-model options](research/59-memory-model-options.md) are recorded. The choice remains open. |
| Gate 1 | Done (live9, 2026-11-29) | First screen has content; kind-5 empty; 1,900 deferred slots named. The run was NOT killed by the 24G cap (scope peak 14G, no OOM record); what ended it is not known. See `STATE.md`. |

## Overall, toward "playable at 30 frames a second"

```
[███░░░░░░░] 25 to 30 %
```

The user's bar for success is 30 frames a second in play; 720p without lighting or textures counts. The last
bar below is the one that decides; the others only describe what stands behind it.

---

## 1. The idea works in isolation

```
[██████████] 100 %
```

| Item | Size | State |
|---|---|---|
| Driver memory in 64 KiB pieces at chosen addresses, with aliases | M | measured (tests, natively and inside Wine) |
| The same at the title's size (10 GiB) | S | measured |
| One sparse buffer mirroring the title's address range, bound lazily | M | measured |
| A draw reading its vertices through that mirror | S | measured |
| Console shader containers to SPIR-V | L | measured: all 19,104 containers of the recording convert and validate |
| A recording format, a recorder and tools | M | measured: a complete 3-frame recording at the checkpoint |
| A native library loaded into a Wine process | S | measured |

## 2. Playback of a recorded frame on the card

```
[█████████░] 85 %
```

| Item | Size | State |
|---|---|---|
| The frame runs without a device loss | L | measured: 9,381 of 9,386 draws and dispatches, about 40 runs, no fault |
| Off-card check that finds out-of-range reads before a run | M | measured |
| Indirect draws bounded on the GPU | M | measured: 0 of 6,693 commands emptied |
| Render targets dumped as pictures | S | measured: 115 targets |
| GPU time of the frame, by pass | M | measured: 64 to 70 ms (compute 46, graphics 12, our clamp 7), with known gaps in the inputs |
| Compute passes fed real inputs (reserved address buffers, all textures) | M | not started; this is why the GPU time has unknown net error |
| A finished, lit image | L | measured on the card (run 8, 2026-11-29): the final image has the scene and a correct HUD; about half of it clips to white, cause unmeasured |
| History inputs from the frame before | S | not started |

## 3. The title running live on the new codebase

```
[███████░░░] 73 %
```

| Item | Size | State |
|---|---|---|
| Loader and console system code vendored behind a facade | M | measured: builds, byte-identical to the old tree |
| The title boots on the shim | M | measured |
| The title loads the save and runs in the world | L | measured (null backend at the 30 limiter; native backend reached 1.6 to 4.2 presents/s in run 8 at 3,924 to 13,251 draws per present, research/38) |
| Every refusal and unfilled call is logged | S | measured |
| Batches cross to the native renderer (ABI 3) | L | measured: 270 draws issued on the card in the first live run |
| Completion comes back to the title (fences, bottom-of-pipe values) | M | measured in the self-test and the first live run |
| A copy stage for title memory | M | measured in a drawn world (live18) at 452 to 464 ms per present; run 8's 120 to 330 ms was a world in which placed views were null |
| The window: own window, MangoHud | S | measured with the title |
| The window: the title's own window | M | measured with the title (`live2`) |
| Orderly shutdown | S | measured in the self-test; not with the title |
| Shared title memory in the live title (the pool at title addresses) | L | Pool overlays measured in pool1–pool4. Renderer startup, mixed slot reads and GPU-only fallback binds are built (research/48 steps 1, 3 and 4). CPU verification pending. |
| GPU results reach title memory; waits and queries honoured | L | not started |
| Containment of a lost device in a live run | M | measured once (live14): a GPU page fault lost the device, the process ended by itself with status 87, the desktop stayed up |
| The native view table bounded | M | measured (live15): constant and placed views are written into their slots; private memory in the world 81.5 to 0.5 MiB a second with the renderer idle |
| Memory bounded while the world is drawn | M | video memory measured flat in the world (live19: 5.70 GB from 60 to 120 s, where live18 went 7.2 to 9.5) after a finished submission's command buffers are freed; private memory still grows about 4.8 MiB a second (one minute, one run) |

## 4. A correct picture

```
[████░░░░░░] 42 %
```

Second priority by the user's decision; community forks work on the same problems.

| Item | Size | State |
|---|---|---|
| Geometry, depth, material layers | L | measured: recognisable in playback and in the live world (live17, live18: the user's screenshots) |
| Samplers from the title's sampler heap | S | built |
| Lighting and composition | L | measured on the card (run 8): the composite and the final image have content; a white area over about half the final image is open. Live (live17, live18): the sky is right, every other surface is black or the lower two thirds are white, the sun is a black disc |
| Textures within a memory budget, the needed ones first | M | measured: 0 refused (24,620 before), 1.51 GiB of 3 |
| Blend, depth and cull state of plain pipelines | S | built; the recorded title uses none |
| Sample masks, topology 17, queries | S | topologies 6, 17 to 20 built and seen working in live run 5 (`c471ebd`); sample masks and queries not started |
| The reserved address buffers (t254, u253) | M | not started |
| The UI layer (2D menus) | M | measured live: the prompt screen is right (live9 to live16); in the world a tip box is placed right with right button glyphs, and every short lowercase letter of its text is a solid block (live17, live18) |
| A picture from the live title | L | measured: the intro video draws right with the movie-plane path (live16, pictures seen); the world draws with right geometry and sky (live17, live18). Open: empty (0,0,0,0) frames in the intro, the lighting, the text |
| The intro, splash and settings at 30 frames a second, as the forks have | M | not done: 26 to 27 presents a second (live19; 18 to 20 before); the largest cost is one root view window of 171 MB read every present, in memory that write-watch refuses |
| Everything the user will report once there is a picture | L | not started; no size can be given |

## 5. Thirty frames a second in play

```
[████░░░░░░] 40 %
```

| Item | Size | State |
|---|---|---|
| A way to measure the card's cost of a frame | M | measured (the stopwatch and the per-pass breakdown) |
| A way to measure the ceiling with nothing drawn | M | measured: 14.4 presents/s in settled gameplay with baseline pacing, 15.6 with immediate frame events, and 15.6 with both bypasses |
| The leak in our layer fixed | S | measured in Run A: record buffers settled at 108 MiB while view definitions continued; the native view table that those definitions filled is bounded since live15 |
| A ledger of where a frame's wall time is spent waiting | M | measured in Run A: 60.4 ms per frame in shim scopes on the presenting thread |
| The remaining frame time named | M | measured (`wait1`): 16.9 of 18.6 ms on the presenting thread is infinite `WaitForSingleObject` on nine handles; which threads signal them is not measured |
| The cause of the wait found | L | measured dominant scope: bottom-of-pipe writes on the presenting thread. The guarded repeat attributed 40.35 of 40.40 ms/frame to the protection query and range check (`docs/research/28`) |
| The title holding 30 with nothing drawn, at the checkpoint | L | measured once (`bopcache1`, query cache on): 27 to 29 presents/s in the last minute, held by the 33.3 ms pacing wait; repeated by `bopcache2`. Each run has one 30 s bucket at 16 to 18, cause unmeasured. With pacing off (`bopcache3`): 40 presents/s, frame 24.9 ms |
| Shared title memory, so the copy stage goes | L | the copy stage itself was cut from 514 to 120 to 330 ms a present by cheaper and fewer reads (`research/38`); what is left needs this item. Reference implementation read in the VIctory-xmem fork (`research/39`). Step 1 of three measured (valid Vulkan declarations, extents, seven card tests; `docs/research/31`); steps A and B (about 7 sessions) not started |
| The card's cost under 33 ms: resolution, compute inputs, settings | L | not started; untried lever: tell the title it is a Series S |
| Pipelines compiled ahead, no hitches | M | not started |
| The native side's cost per frame known | M | measured in a drawn world (live18): 794 to 956 ms a present at 42 to 47 submissions and 7,249 to 12,443 draws; copy stage 452 to 464 (descriptor heap read 226 to 300, descriptor buffers 90 to 121, root views 66 to 96); a lighter period 334 ms. Run 8's 236 to 637 ms was a world with null placed views |
| The descriptor heap read bounded by what a submission can reach | M | measured as possible (live18: a sync's reach touches 6 to 8 of 608 parts, none heap-wide); the bounded read is being built, not run |
| The world drawn without a device loss | M | measured twice (live17, live18) with the shader index clamp; one loss before it (live14); the cause of that loss is not established |
| Thirty frames a second measured in play with MangoHud | L | not started |

### What moves bar 5

The bar counts items, and most of its items are ways of measuring. By the measure that decides, a drawn world
is at about 1.6 presents a second against 30 (live19: 608 ms at 12,521 draws): twenty times too slow at the heavy spots.

| If the next run shows | Bar 5 goes to about |
|---|---|
| The bounded descriptor read is safe and `desc_heap` falls from 226 to 300 ms toward a few ms | 45 % |
| The copy stage as a whole under 50 ms a present in the world | 55 % |

---

## What ran, in order

1. Report on the console interface; decision to start a new codebase; repository, design and experiments.
2. Three capture runs; the third gave a complete recording.
3. A faulting replay run in a loop reset the card 15 times and took the desktop down. Rules since then are in
   `docs/STATE.md`.
4. Playback: the crash cause (a heap capped below the title's size), the frame on the card, the stopwatch, the
   breakdown.
5. The live title: vendored code, boot (three fixes, all sizes rounded to 64 KiB where the console is finer),
   the world, the first live run through the renderer, the window.
6. The ceiling run with nothing drawn: about 11 presents a second with the machine half idle.
7. Run A with the ledger and the view-record fix: 14.4 presents/s with nothing drawn. The kernel log check
   found zero AMD GPU faults, timeouts and resets.
8. Run B with immediate frame events: 15.6 presents/s in settled gameplay, with more draws per frame than A.
   The kernel log check found zero AMD GPU faults, timeouts and resets.
9. Run C with both pacing bypasses: 15.6 presents/s in settled gameplay, with more draws per frame than B.
   The kernel log check found zero AMD GPU faults, timeouts and resets.
10. The presenting-thread baseline: 11.8 presents/s with a workload close to Run A. All 88 bottom-of-pipe
    stores ran on the presenting thread. The kernel log check returned zero.
11. First guarded run: 17.4 presents/s at 1,473 draws and 1,776 dispatches per frame. The guarded path
    handled every reported write. The kernel log check returned zero.
12. Second guarded run: 16.4 presents/s at 1,389 draws and 1,745 dispatches per frame. The protection query
    and range check consumed over 99% of the guarded write scope. The kernel log check returned zero.

11. The query cache: the null-renderer rate reaches the 30 limiter (two runs), 40 with pacing off.
12. The view index and the named waits: 54 to 56 presents/s in a lighter scene; the presenting thread waits on
    other title threads.
13. Shared memory: step 1 and both halves of step A built and tested apart; the open questions written down.
14. Card runs R1 to R4: the lit image has the scene; the final and UI images stay flat.
15. The second live run: gameplay reached with the real renderer at 0.6 presents/s, black, no 2D menus.

16. 2026-11-29 morning: two parser fixes give the replay a real final image; five live runs stay black.
17. The copy stage: per-slot cost, call sites, once per present; gameplay from about 1,170 to 240 to 640 ms a
    present. Live run 6 crashed in radv on a destroyed image; fixed.
18. The forks VIctory-xmem and coasting read; VIctory-xmem built and run twice (same crash before gameplay). The
    user then ruled: other forks are for reading only.
19. 2026-11-29 late: the presentation rows of the 2D audit (retail plane fields on the wire, the draw log prints
    them, the renderer composes a second plane and crops a source rectangle; two compose card tests, kernel log 0).
20. Gate 1 (live9): the first screen has content (presented, intermediate, window — the user saw flicker); kind-5
    unsupported is empty; 1,900 deferred slots named; the scope's 24G cap killed the run at 103 s (exit 137).

21. Live runs 10 and 11: the intro draws; glitches with the texture refresh budget, clean without it.
22. Memory: the 24G cap did not kill live9; live12 measured 82 MiB a second of private growth in the world and
    the native view table as its cause; deduplication reached 20 % (live13); writing constant and placed views
    into their slots removed the growth (live15: 0.5 MiB a second).
23. Live14: a GPU page fault on entering the world, device lost, desktop up. A shader clamp on run-time heap
    indices followed; live17 and live18 drew the world without a loss.
24. The intro in the forks: `victory-linux-nvidia` has a path of its own for video planes (ported, live16: the
    picture is right, the speed is not) and guards for memory that write-watch refuses (live16's probe: refused
    for every root view, descriptor heap and video plane).
25. Live18: the first honest cost of a drawn world, 794 to 956 ms a present; the reach of a submission touches
    6 to 8 of the descriptor heap's 608 parts; video memory grows.

## Claims of the day that were wrong, and their corrections

- 2026-11-29 evening: "the scope's 24G cap killed live9": wrong; the scope peaked at 14G and no OOM was logged.
- "The presented image had 3 distinct values": wrong; Claude cut a log line mid-number, it was 327.
- "The draw log caused the intro's stutter": wrong; live11 stuttered without it.
- "The refresh budget shows a frame half converted": wrong as stated; the budget only makes whole textures late.
- "Most view definitions are repeats": wrong; 20 % were (live13).
- "Write-watch can serve the root view buffer": wrong; refused for all 363 ranges (live16).
- "The forks made their picture fixes over months": wrong; the forks are days old.
- "Run 8 measured gameplay at 236 to 637 ms": true of a world with null placed views; a drawn world is 794 to 956.

- "The card spends 4 to 5 ms a frame": wrong; the card was about half busy at 98 ms in the old layer, and the
  replay reads 64 to 70 ms.
- The size of the live-title work, guessed at 8 to 15 sessions: the plan that read the code says 28 to 31.
- "30 frames a second is not reachable on this card": too strong; the reading is at the console's resolution,
  and resolution trades the card's cost down.
- "The 8 dispatches that each hung the card now run clean", said of the wrong recording; later confirmed on the
  right one.
- "The region scan explains the slow `VirtualQuery`": not in the title; the largest region is 1.1 GiB (about 16 µs).
- "The live copy stage costs 167 to 260 ms a frame": wrong; the counter is cumulative and never reset. The three
  presents it covered cost 167, 18 and 75 ms with 0 to 1 draws. Its cost in gameplay has not been measured.
  Measured since: 72 ms a present in the menus (`live2`).
- 2026-11-29: the copy stage in the intro projected at 12 to 20 ms from the benchmark: live it was 23 to 24 ms.
- 2026-11-29: once-per-present staging hoped to remove most of the copy stage: run 8's counters allow about 45 of
  330 ms, and it is unsafe for the descriptor heap.
- 2026-11-29: the UI draws guessed to sample missing textures: wrong; the 26 blended draws sample none.
- 2026-11-29: proposing baseline runs of another fork: not what the user wants (forks are for reading).
- 2026-11-29 late: the first compose pipeline drew nothing and the composite read back as zeros: the
  `PipelineColorBlendAttachmentState` default has an empty colour write mask (the title's pipelines set it
  explicitly). Caught by the compose card test before any live run; the mask is now `RGBA`.
