# 04. The title: what is known about how it uses the console

This file records facts about the title's executable and its behaviour, found by running it under the old emulator and by static reading of its code. Rules for this file: no game bytes, no disassembly listings, no shader or asset contents, no strings from the game, and no text from Microsoft headers or documents. Code addresses are written "title+0x..." and are offsets in the title's executable image; they are facts about the binary. The names of API functions, struct names, method offsets in interface tables and counts are in our own words.

Run and executable observations refer to NOTES.md (2026-11-28 snapshot) and project memory notes where cited. Labels: **measured** (run or static read on this machine), **sourced** (from a named source), **guess**.

## 1. Executable properties

- The old tree records that the title reports D3D12 interface version 2.4.
- The title's exe in `<title-dir>` has 299,257 functions in the exception table; the code section is about 100 MB; no anti-disassembly seen (static read, NOTES.md L1349-1350).
- The game runs as 58 `title-main` threads under Wine (measured, run 26, L1033, handoff). It has a watchdog (section 8).

## 2. What the title asks of the console GPU API

### 2.1 Coverage in runs 51–60

The logs contain no unimplemented-method reports. Those runs provide no evidence of bugs from unwritten slots.

### 2.2 Static count of device calls

The executable analysis counted 35 methods reached next to a load of the device pointer. The two static passes found 85 references and 71 sites over those same 35 methods. The difference remains unexplained. Three of the 35 had no handler in the old emulator and none was logged as called. The count excludes calls reached another way, including pipeline stream creation (old run notes and [public VIctory fork, device.rs](https://github.com/fxceless/victory-fork/blob/368967f8fea2a982cea134c5a051b2afe7d9fc8f/crates/victory-gpu/src/device.rs#L448-L472)).

- Runs 57 and 59 recorded no pipeline-stream parse stops.
- The title uses mesh shaders with indirect draws and compute shaders that fill their argument buffers on the GPU (see section 6).

## 3. The precompiled-pipeline loader and its fallbacks

- The old emulator logged and failed two boot-time precompiled-pipeline calls ([public VIctory fork, device.rs](https://github.com/fxceless/victory-fork/blob/368967f8fea2a982cea134c5a051b2afe7d9fc8f/crates/victory-gpu/src/device.rs#L349-L393)).
- How often (measured, runs 57 and 59 logs): the graphics method reached call 16,384 and the compute method call 2,048, all between 18:18:31.49 and 18:18:33.07, under two seconds at boot. The stub logged only powers of two, so true counts are 16,384-32,767 and 2,048-4,095. The observed lower bounds total about 18,000.
- Static read (second pass, 2026-11-28): in the compute path title+0x247fd30 calls a lookup-and-load helper at title+0x2480050; if it returns null the next instructions create the pipeline through the ordinary compute path. In the graphics path title+0x24774c0 attempts the whole shipped set in a loop at boot. Later title+0x2479760 tests for a loaded base pipeline; if present it calls title+0x2479f40, which ends in the derive-from-base call (not implemented by the old emulator and never reached, because no base pipeline ever loads); if absent or null it creates the pipeline from a stream. The public fork implements the ordinary compute and stream creation handlers ([device.rs](https://github.com/fxceless/victory-fork/blob/368967f8fea2a982cea134c5a051b2afe7d9fc8f/crates/victory-gpu/src/device.rs#L448-L470)).
- The static read found both fallbacks, and the runs 57 and 59 logs show the ordinary paths. Neither log reports a call to the unimplemented derived-pipeline handler. Failed loads cost no draws in those runs. Implementing the loader could make shaders available at boot. The second pass supersedes the first pass, which stopped at the failing function's cleanup.
- Ordinary-path volume (measured, run 57 log): An earlier estimate put pipelines made with translated shaders at about 3,400 (1,429 pixel, 1,211 compute, 860 mesh, 304 vertex translations). Those four add up to 3,804, which is the number of `victory_gpu::pipeline: shader` lines in the run 57 log, so they count shader translations per stage, not pipelines. The log has 3,530 lines of the `victory_gpu::pipeline::host: host pipeline` kind (counted 2026-11-28 with grep; what each line means was not checked). A separate count: `victory warm --used` made 3,745 pipelines (doc 03, section 6). Take "about 3,500 to 3,800" and do not rely on 3,400.
- Shader population (measured): 25,985 programs found in the game's shader archive, 25,685 translated, 285 do not (fork 9376fd6); on later trees 25,790 programs, 195 do not translate (all 195 are containers with no vertex, pixel, compute or mesh program) (L784-785); 25,782 with 203 not (run 24 tree, L725). 52 of the compute shaders belong to a ray-tracing acceleration-structure builder DLL that the title loads; skipping them lets the title run (L141-144, L168).
- Shipped shader code is GFX10 (RDNA2-class) machine code in a console container (project CLAUDE.md). The host reports wave lanes min 32, max 64 (run log, L379-380). That the console shaders assume 64 lanes is sourced from the xcl project's docs on wave64 on 32-lane GPUs (L63-64), not measured here.

## 4. Memory: types, page mapping, physical pages

### 4.1 Memory model
- VIctory's XMem implementation masks console GPU-access bits when deriving host protection. It also drops write-combining because its GPU path reads title memory through the host CPU ([public VIctory fork, xmem.rs](https://github.com/fxceless/victory-fork/blob/368967f8fea2a982cea134c5a051b2afe7d9fc8f/crates/victory-hle/src/modules/xmem.rs#L53-L67)). The emulator tracks descriptor writes driven by the title CPU (measured, run 43, L1051). Use of a cached graphics-memory class and any associated flush behavior remain unmeasured.

### 4.2 Page mapping and physical pages (measured, run 22 probe, 2026-11-25, L303-308)
The title maps and unmaps memory through the console's physical-page calls (the old HLE module is xmem). Census of what lives in title buffers at one moment:

| Class | Buffers | Size |
|---|---|---|
| Title buffers, whole in private memory | 3,269 | 286 MB |
| Title buffers in section runs | 112 | 417 MB |
| Title buffers scattered over several places | 17 | 320 MB |
| All title buffers | 3,398 | 1,025 MB |
| Physical-page views | 61,293 | 10.25 GB, in sections of 6,236, 710 and 185 MB |

- Mapping calls a frame (measured): 1-10 in a usual frame; about 54 maps and 58 unmaps in the checkpoint scene; hundreds to thousands during cutscene and streaming transitions (780-1,030 in a long frame; 4,736 in the worst frame seen; 8,600-12,700 per 30 s in a cutscene burst) (doc 01).
- About 786,000 placeholder blocks of 64 KiB are tracked by the old xmem (run 32, L916-917), so the physical pool is reserved in 64 KiB units.
- The title runs with 58 threads that fault at a combined rate of 17,260 minor faults a second (L1034) and holds 32,800-43,400 live mappings (L691-692).
- Title memory use under Wine: RSS 11-14 GB in runs 24-25 (L731, L806); the fork's author reports 40-46 GB private on Windows (not seen here).

### 4.3 What writes where (measured, runs 54 and static read of 2026-11-27)
- 366 block-opening write faults a frame come from only 216-265 distinct instructions; 50 % from 7 instructions, 80 % from 20-23 (fault books, L1325-1330).
- The top fault sites lie in the title's own code, a video-decoder library, a general copy routine in a support library not yet identified, and the emulator's own code (which libraries: see NOTES.md L1337-1346; names omitted here). The video decoder writes its picture into guarded memory.
- Descriptor-table writes: two routines in the title (title+0x4d9efd0..0x4d9f1f0 and title+0x4d9f200..0x4d9f3b2) write 32-byte descriptor records through AVX stores into a window of 0x8000 bytes from a destination base that comes from the title's allocator (title+0x2484aa0 and title+0x4d9f450); routine A has only 2 direct callers (title+0x32130 and title+0x248c2a0). Each input word picks a 32-byte record from a per-object cache by its low 11 bits and stores it at an offset taken from the remaining bits, always inside the 0x8000 window. A hook at routine A's entry would know the whole range before any store (guess, untested) (L1351-1359). Six of six descriptor record stores of the title can be patched by the old emulator's port (run 43, L1051).
- Counted objects: the title releases reference-counted objects with atomic decrements on a counter 0x10 bytes into the object; image-wide 4,756 sites of such decrements and 5,741 increments; locked forms by count: cmpxchg qword 16,038, dec dword 10,192, cmpxchg dword 9,665, inc dword 7,284, xadd dword 2,160, cmpxchg word 2,036, or qword 1,368 (static count, L1363-1367). The release function title+0x4dd1d70 has 126 callers (80 bytes). These atomics are on memory the old emulator guards; the emulator's store decoder did not understand the decrement form (about 27 a frame "not understood").
- Flag stores: `or byte [m]` 17,930 sites (94 % in forms the old store decoder accepts), `and byte` 8,739, `mov byte` 124,622 (static count). A known flag site is at title+0x4e9d2ae/+0x4e9d84f/+0x4e9d821 (the biggest, +0x4e9d821, 531 stores a frame).
- Per-object record templates at title+0x2474a90 and title+0x188430 (19 and 52 callers) and title+0x4e9b480, using `lock cmpxchg` to take a slot.

## 5. The sample mask finding (settled in part, 2026-11-28 review)

- The executable analysis and old emulator inspection below identified a 64-bit sample-mask override. The old emulator installed a no-op handler for that method.
- **Measured (static, byte-level classification of all 390 accesses to the title's stored mask, second pass 2026-11-28):** 186 of them store all ones and 5 store a computed value (title+0x13c07d3, +0x175e33d, +0x35a6385, +0x4e58038, +0x55bd009). The 186 + 5 = 191 classified stores leave 199 unclassified accesses. They are likely reads (guess). The setter at title+0x4e57ff0 takes an 8-bit level and a flag, builds a 64-bit mask from the level (title+0x4e58060), and inverts it when the flag is set. The state flush at title+0x32520 passes the mask to list method 0x470 when it changed.
- **So the title does write computed masks, at five places.** Which values, for which objects, and how often per frame is unmeasured.
- The author's reading (a guess): a screen-door fade by level, the inverted pattern for the other half of a cross-fade; if so, faded objects are drawn in full by the old emulator.
- **Retracted:** the first pass examined nine writer functions and found only all-ones stores. The expanded count above supersedes that result. Dirty-bit handling remains unverified.
- The test that settles the values is in doc 05, item 8.

## 6. What the title draws with (measured, run 15 capture, 2026-11-24, L217-255)

- One captured world frame (frame 6972): 114,445 events, 4,454 mesh draws (3,732 of them indirect), 621 plain draws and 7,419 dispatches. The main depth target is 2560x1440 D32S8 (format D32_FLOAT_S8X24_UINT, reverse-Z, depth far = 0) with 4,334 draw events on it.
- GPU-driven: compute passes cull instances and meshlets per kind (props, trees, grass, simple, far-LOD) and write indirect arguments into one large "global buffer" that the draws read. The batch lists are 4 bytes per dispatched group, each an offset to a batch record (about 95-96 MB into the buffer); each pass also binds the whole global buffer read-write. Arguments for terrain draws are written by culling compute, not by the CPU (L277-285). The batch tables are CPU-written in title memory; whether the emulator's shadow copy missed writes is the lead that was never closed (run 15 notes, L255; the fork drew the ground from run 21).
- A depth pyramid (1024x512 R32F, 10 mips) is built each frame and also reads a 128x72 CPU-written occlusion buffer (L250).
- Many dispatch and draw calls are indirect; 2,112-6,418 indirect executions a frame were dropped in early runs until a clamp shader that Wine's compiler could not build was fixed (L47-49, L146-148).
- In a world frame, bytes in title memory are read by the GPU through shader addresses (flat or global loads) and root descriptors, not only through descriptors; "scalar memory read as data" accounted for about 374 vertex and mesh draws dropped a frame in run 4 until fixed (L121-123).
- Ray tracing exists in the title (a BVH builder DLL and tracing passes for reflections); the old forks keep it off by default (run 24, L733-735). The title's settings file lets it be turned off, and async compute and transfer queues can be turned off (L257-258). Neither changes the ground bug.
- Neural-network compute ops: 65 programs with 16-bit loads and stores through typed table views, all compute, belong to a "graph ops" family; 12 more programs use half precision only through format loads, one extracting face blend shapes, 11 for lighting (run 35 census, L985-992). The face animation depends on them.
- GPU-written data the CPU reads: ocean height and displacement maps feed CPU physics (without read-back boats sink every run; `findings.md`). Mostly GPU stores go unread by the CPU: about 96 % of GPU stores into title memory are overwritten before any CPU read (xcl #1640, from AnyPS5 data; sourced, not our number; L549-552).

## 7. Frame scheduling, presents and statistics

- Present: the title waits at Present for 30-45 % of a frame (measured, doc 01). Title threads burn about 2.7-3.1 CPU-seconds a second regardless of fps (guess about why: a spinning job system; unmeasured).
- The old emulator returned success with a zero count for frame statistics. tessera also keeps no timing samples (see `crates/tessera-shim/src/frame.rs`).
- Frame pacing of simulation: one step per frame, delta time clamped to 1/15 s (old emulator `frame_rate.rs:26-33`, per memory note; this is the emulator's choice, not a title fact). Cutscene and loading time rely on real time; whether cutscene audio keeps real time under slow frames is unknown (L673-674).
- A Windows port's authors report 30 fps (their cap) up to about 4,000 draws and 10-18 fps at 7,000-11,000 draws (sourced, AnyXboxX, L1418-1420; not our measurement).
- Loading: the title holds all 79 of its local files open (208.2 GiB) and made 10.6 million read calls in 14.5 minutes through the storage-decompression path (run V, L710-716).
- Game saves are files under the data directory. Run 28 did not request the story save slot, and the player reported being unable to save. The cause remains unresolved (L866-869).

## 8. Watchdog, crashes and hangs

- The title has a watchdog loop that, when a submission stalls too long, writes to address 0 deliberately: fault at title+0x23cf683 (write 0x0), reached from the loop at title+0x2215c35 (measured, run 14, 2026-11-24: a RenderDoc capture stalled submissions 24,818, 3,593, 1,070 and 650 ms and it fired). A matching hook for those two addresses exists in the old emulator (VICTORY_NO_WATCHDOG). Also seen on a long-frame run 17 (frame 9009).
- Crashes in title code (measured): title+0x4f28e0f (run 6) and title+0x4dd4472 (run 8) about 25-30 s after a particular ray-tracing compute shader started; both stacks share outer frames title+0x2215eca and title+0x221c29c; the same exe with that shader skipped ran 1 min 50 s without crash (L128-135). Title+0x4e9b578 read of null address (run 48, L1197-1199; not shown to be caused by the mode under test).

## 9. Counts per frame (title-side)

| Count | Value | Source |
|---|---|---|
| Draws a frame in world | 2,200-3,400 early (run 21); 3,874-4,079 boat; 5,200-6,500 checkpoint; up to 9,100-11,500 in cinematic cameras | L291-292, L938, L1208, L848 |
| Dispatches / mesh draws in capture | 7,419 / 4,454 | L220 |
| Command-list calls | about 55,500 (this machine, uncorroborated number from memory notes); 36,000-67,000 in the 7900XTX author's scenes | doc 01 |
| Descriptor tables asked / made | 18,549-18,882 / 11,033-11,301 | doc 01 |
| Pipelines made through ordinary methods | about 3,400 by run 57 (earlier estimate) | Reconciliation with log and warm-up counts in section 3 |
| Title threads | 58 `title-main`; 8 workers on CPUs 0-7 | L1033 |
| Handles | 252 ntsync handles | L1226 |
