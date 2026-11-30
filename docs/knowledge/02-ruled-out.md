# 02. Ruled out: what was tried and did not help

One entry per experiment. Each says what was tried, the run and date, the result with its source, and what it rules out for a new design. "Refuted" means a measurement contradicted the hypothesis. "Inconclusive" means the test could not tell. Sources are `<work>/NOTES.md` line numbers (snapshot of 2026-11-28) unless another file is named. Where the old design is VIctory, "the layer" means its GPU crate.

A caution that applies to the whole list: most of these were tested inside the old design (copy-based memory sync, Wine address-space calls). A null result there rules out the idea as a fix for that design. It does not always rule it out for a design without those costs. Each entry says which.

## A. Zero-copy and in-place memory

### A1. Import title memory into the GPU in place (VICTORY_INPLACE), runs 22-26, 2026-11-25
- Tried: open the title's own memory as a D3D12 heap (OpenExistingHeapFromAddress) so the card reads and writes it without copies. Private memory opened as a heap works whole and in part, and CPU and GPU see each other's writes with no calls between. A reserved section is refused. A committed section opens (run 22 probe, L303-305).
- Census of what the title has (run 22, L305-308): title buffers 3,398 / 1,025 MB, of which whole private 3,269 / 286 MB, section runs 112 / 417 MB, scattered 17 / 320 MB; physical-page views 61,293 / 10.25 GB in sections of 6,236, 710 and 185 MB. INPLACE=1 put only one 4 MB window in place.
- Result: frame 1,164 ms (run 22), 1,029 ms (run 23); no gain. Run 25: the submit thread of vkd3d-proton lived in the kernel, vkd3d_queue 10.1 s of kernel time in 15 s, process kernel time 15.3 s against 3.6 s without it (run 26b, L336-345). Why is a guess: amdgpu revalidating imported host memory on every submit. Backed by the standalone test (doc 03, section 3): 1,024 host-pointer imports cost 19,174 us a submission.
- Rules out: importing many separate pieces of host memory as host pointers (userptr) under Linux/RADV. Does not rule out one driver-allocated buffer mapped in pieces (doc 03 export test, flat 43 us).

### A2. In-place views of the title's own section view (VICTORY_INPLACE_VIEWS), run 24, 2026-11-25
- Tried: import a committed section's view with OpenExistingHeapFromAddress1. Hypothesis: coherent under Wine.
- Result: refuted. The import opens ("ok") but the GPU reads the view's bytes false, sees later CPU writes false, and the CPU reads GPU writes false, by copy and by shader. It shares no pages under Wine (L324-325).
- Rules out: host-pointer import of Wine section views. The later-found reason (sourced, not measured here): AMD refuses userptr for file-backed (memfd/shmem) mappings; libdrm passes an anonymous-only flag and amdgpu returns EPERM (L539-541), matching udmabuf test case C.
- Also reported by others (sourced, not measured): under Wine with vkd3d-proton, memory imported from MEM_WRITE_WATCH allocations reads zeros on the GPU (upstream VIctory #880, L548).

### A3. Zero-copy for everything: the lessons from other emulators (research, 2026-11-25, sourced)
Web research, not measured here (L536-558): GPU reads of system memory over PCIe can blow up GPU time (upstream #844: in-place buffers read at about 30 GB/s from the CPU but GPU time rose 0.3 s to 5-15 s a frame; #1147: scattered GPU access to imported system memory 0.3-0.4 GB/s against about 10 sequential). A reporter on AnyPS5 data: in-place reads were 49 of 106 ms GPU, and copies of vertex and index ranges into video memory cut draw time 39.6 to 29.0 ms and 33.8 to 16.3 ms. Rules out: treating all title memory as GPU-readable system memory. Hot GPU-read data (vertex, index, render targets, textures) wants video memory.

### A4. Wine's anonymous section as a udmabuf source
- Tried: memfd of Wine's anonymous section, sealed against shrinking (needed by /dev/udmabuf). Result: EPERM, Wine does not create them with sealing allowed (test control in `wine_section_test.c`, L533, L519). Rules out using Wine's own sections for udmabuf without our own memfd.

### A5. A shared (memfd) mapping as a host pointer
- Native test C (udmabuf_test, 2026-11-25): the driver refuses it; private memory was needed. See A1 and doc 03.

## B. Copy-back (GPU to title memory) and write tracking of shaders

### B1. Copy-back ceiling test: VICTORY_NO_WRITES, runs 28 (2026-11-25) and R (2026-11-25)
- Tried: declare no shader-written range so there is no snapshot, compare or copy-back.
- Run 28: not faster on light scenes (487-874 ms against 190-280 ms in run 27), mixed on heavy ones (L359-368). The "500 ms floor outside the timers" was later corrected: it was the pipeline-wait budget, caused by worker stack overflows (L372-399).
- Run R (L559-571): speed was up (all-frame median 310 to 114 ms; our GPU work 86 to 1 ms) but the picture broke: cutscene frames dark with subtitles only, the playable scene black except the HUD prompt. Reason (the author's reading of the code, not traced step by step): in that design title memory is the source of truth for later uploads, so without copy-back later refreshes upload stale title bytes over GPU results.
- Rules out: skipping GPU-write tracking while the card holds a copy that title memory feeds. The claim from other projects that about 96 % of GPU stores are overwritten before any CPU read (xcl #1640, sourced) does not translate into "skip copy-back" in a copy-based design. Does not rule out lazy or elided copy-back in a design where the GPU copy is authoritative until a CPU touch. That lever is the one the notes call "up to 2-3x" (L570-571).
- A related requirement found elsewhere (the 7900XTX document, other machine): ocean height and displacement textures written by compute are sampled by the title's CPU physics, and without read-back boats sank every run. So some GPU writes must reach the CPU.

### B2. Lazy copy-back by page protection, deferred 2026-11-25 ("Code maps", L470-473)
- Idea: make GPU-written title ranges NOACCESS after a submission and resolve on the title's first touch (a fault handler) or before runtime or kernel access.
- Not built. Reasons recorded from code reading by three agents: ReadFile into a NOACCESS range fails and the title retries forever; merges read title bytes first so a GPU result would be lost; DStorage, timestamps, detile and remap each need a flush hook; nothing traps the title's own CPU reads today (correctness comes from settling at fences, presents and synchronous submissions). Risk judged high.
- Rules out nothing by measurement. It is a design deferred. For a new design: a shared-memory design does not need it for CPU/GPU visibility, but still needs the GPU-to-GPU "who owns the bytes" rule.

### B3. Copy-back speed fixes
- Run P (2026-11-25), in-place copy-back writes (WRITE_PLAIN): 730 writes a frame, 34 MB, 0 fallbacks; copy-back unchanged (116 ms against 114 ms). Copy-back time is not the write (L485-489).
- Run 24b (2026-11-25): the hypothesis that the fetch from video memory dominated copy-back was refuted: card_back 0.0 ms; all of 592-1,063 ms was "the rest" (L326-329).
- Run Q: a separate copy queue for fetches (QUEUE2) did help: about 17-20 % faster at equal load (L492-499).
- Run O: asynchronous submit (ASYNC_SUBMIT): render thread in submit calls 197 to 1.6 ms, usual frame unchanged (N median 321, O 316 ms). The wait moved to the present, which settles everything (L480-484). Rules out: moving work off the title's render thread when the same chain still gates the present.

### B4. Precise write tracking by shader analysis (run S, 2026-11-25)
- Declaring title memory written only when the shader has a store or atomic (writes_memory) was part of run S. Combined with a range lock, the all-frame median fell 310 to 255 ms and the texture wait during remap fell to 0 (L644-654). It worked, in the old design. Not a negative result; kept here because run S's heavy scenes (5,000+ draws) did not gain.

### B5. Our GPU hash/compare cost
- Run T (2026-11-25): a parallel page hash took our own GPU work at 5,000+ draws from 111 to 12 ms (L662-667). Confounded with upstream commits.

## C. Write tracking of the title's memory (CPU writes)

### C1. Kernel-side write tracking with userfaultfd write-protect async mode and PAGEMAP_SCAN (VICTORY_KERNEL_WATCH), runs 46-48, 2026-11-26/27
- Tried, three forms (L1112-1200): (1) sweep all armed blocks at every submission; (2) sweep lazily per 4 MiB piece once per submission; (3) one round a frame, with "hot" blocks left unarmed and copied at every asking.
- Facts it established (doc 03): the kernel tracks writes to Wine section views with no fault, per mapping (writes through an alias are not seen), kernel writes (ReadFile) are seen, and a re-created mapping must be registered again.
- Result: frame 345 ms (form 1, 9,480 draws; control 127 ms at 9,000), 151 ms (form 2, 6,430 draws, against 110-121 with guards), 228 ms (form 3, 5,900 draws). Form 1: 20-21 sweeps a frame taking 270-290 ms with 82,000-87,000 kernel askings (3.3 us each). Form 2: 18 submissions a frame, 8,000 pieces swept, 15,979 askings, 83.4 ms. Form 3: intermittently corrupted in the player’s observation, and the hot blocks copied every time cost more than the guards (L1189-1193).
- Lesson recorded: guards cost by blocks written (about 540 a frame, dear each); the kernel asking costs by memory looked at (pieces times submissions), whatever was written. About 80 us a block for a full guard cycle; the layer looks at about 26 GB of ranges a frame (L1194-1196).
- Run 48 ended with a crash in the title's code (read of a null address at title+0x4e9b578) two minutes in; not shown to be caused by the mode (L1197-1200).
- Rules out: polling a whole large range set per submission. Does not rule out kernel tracking when asked once per frame over a small set, or when the memory is not shared with the GPU at all (no tracking needed).

### C2. The guards' own tuning: all null in the old design
All same-run A/B (VICTORY_AB) unless noted. Each did what it said and the frame did not move.

| Switch | What | Run, date | Result | Source |
|---|---|---|---|---|
| PORT_GUARD | lock-free guard port | run 29, 11-26 | guard waits 10.2 to 0.9 ms; frame 90.7 vs 89.3 | L876-884 |
| ASK_SPREAD | spread kernel askings | run 29 | frame 90.3 vs 88.7 | L880-881 |
| LANE_CORE | fork's CPU-set pinning of the lane | run 29 | does nothing under Wine: Cpus_allowed_list stayed 0-11 | L874-875 |
| GUARD_ALL | word test for clean ranges | run 30, 11-26 | 89.0 vs 89.1 ms | L892-899 |
| COPY_BESIDE | copies done beside guards | run 27, 11-26 | small | L835-846 |
| PORT_DESCRIPTORS, PORT_JOURNAL | descriptor record patching | run 43, 11-26 | work under Wine; no gain seen (weak comparison) | L1049-1054 |
| STATS_LEAN | fewer clocks per call | run 49, 11-27 | inconclusive (phase noise about 6 ms) | L1209-1211 |
| STORE_MANY, RECORD_BESIDE | more stores handled beside guards | run 55, 11-27 | 780 more stores a frame beside, same blocks opened, frame unchanged | L1371-1388 |
| ASK_SHORT | short-circuit empty askings | run 56, 11-27 | 952 of about 1,170 askings ended early; lock wait 28.75 to 28.80 ms; frame unchanged | L1390-1411 |
| making no-op refreshes free | 5,300-5,900 a frame cost 6-7 ms | run 44-45, 11-26 | not worth doing | L1062-1068 |

What worked in this family: STORE_BESIDE (stores decoded and applied beside the guards): guard waits halved, refreshes down about 15 ms, frame down 5-10 % at 3,500-6,500 draws (run 27, L843-846); HELD_BY_XMEM (xmem reports its placeholders so the guard stops probing holes with VirtualQuery): refresh wall 41.7 to 27.1 ms, frame 89.6 to 84.0 ms (run 32, L910-918).

## D. CPU scheduling and threads

### D1. The lane on a core of its own, run 52, 2026-11-27 (L1294-1305)
- Set from outside with sched_setaffinity: lane queued time 206-220 to 83-92 ms a second, frame 126.5 to 126.3 ms (n=13, 12). The wait moved to the lane's helpers, which lost a sixth of the CPUs. Rules out lane-only affinity or priority. Priorities cannot rise anyway: RLIMIT_NICE is 0 (L1031-1032).
### D2. Fewer list threads, runs 41/42, 2026-11-26
- 4 threads instead of 8: frame 112.2 to 114.6 ms; list threads' own queueing fell, nothing else moved (L1037-1047).
### D3. Core pinning of title threads
- Not tried as a change. Measured only: the title's 8 workers share one mask on CPUs 0-7, cpuN and cpuN+6 are SMT siblings (L1033, L1224-1225). The WINE_CPU_TOPOLOGY idea (memory `frame-pacer-analysis-1127.md`) was never run.
### D4. Release build instead of diagnostics, run 50, 2026-11-27
- 100-120 ms against 113-128 ms with diagnostics; no 20-30 % gain. Diagnostics overhead is not the lever on this machine (L1235-1244).
### D5. Wine's thread sampler
- The fork's profiler fails under Wine (SuspendThread returns -1) (L437-439). perf cannot attach (ptrace_scope=1, perf_event_paranoid=2); launch under perf instead.

## E. Memory and mapping

### E1. Huge pages, run 59, 2026-11-27 (L1500-1522)
- The kroeeee fork's THP helper (MADV_COLLAPSE on the port-1 heap, "88 collapsed, 0 not") was in the same run as five other changes. Run 59 was 40 ms under its control run 60 (132-156 against 169-195 ms), but the control build itself lost 80 ms between 21:20 and 23:46 from machine state (27/31 GB RAM used, 11 GB swap, cpu pressure 35 %).
- Result: inconclusive. No split of huge pages from the other changes was run (PORTS=0 / COMPARE=0 / THP=0 not done, L1518). Not a ruled-out idea and not a confirmed one.
### E2. A cache for the allocator's mid-sized blocks
- Proposed after run 57, not built (L1489). No result.
### E3. Memory-saving fork (victory-memory-stack)
- 27 memory patches; none of its switches exist in our tree and patches do not apply. Relevant only if VRAM fallback costs frame time ("falling back to system memory": 140 in run 57, 100 in run 60) (L1520-1522). Unmeasured.
### E4. VKD3D_CONFIG=force_host_cached, run 34, 2026-11-27
- Frame 113.8 ms at 2,903 draws against 83.5 at 3,874 (run 33); 241 draws a frame dropped for lack of a pipeline against about 76; snapshots 14.4 ms unchanged; "new card memory waited for" 1,244,200 waits / 159.4 s against 33,400 / 23.5 s. Harmful; the guess that buffers lived in mapped video memory was refuted (L950-961).
### E5. Mapping pages on sixteen threads
- Reported by the 7900XTX author, not measured here: no more pages mapped, longer frames (`findings.md`).
### E6. Stock Wine, no wineserver change
- Not an experiment that "failed", but a rule-out of leaving it alone: per-remap cost grew from 0.09 to 1.6 ms during a run (runs T and U); the indexed wineserver removed it (run V, L698-709). The growth was linear walks of Wine's view list.

## F. Pipelines and shaders

### F1. Pipeline worker stack size, runs D/E/F, 2026-11-25
- Giving workers 64 MiB and 1 GiB stacks overflowed at the same address: unbounded recursion in a vkd3d-proton/dxil-spirv path, not a small stack (L404-407). Root cause: dxil-spirv bug fixed upstream 694cc67, not yet in a vkd3d-proton build at the time (L415-419); confirmed fixed in-game in run N (L452-453).
### F2. Empty pipeline library
- vkd3d-proton rejects a non-null zero-length blob; fix is a null blob. After the fix the first saves under Proton happened (run J, L421-434).
### F3. Implementing the title's precompiled pipeline loader
- Dropped from first to last priority because every pipeline has an ordinary fallback path, and failed loads cost no draws in the runs checked. Remaining gain is only knowing shaders at boot. See doc 04.
### F4. Missing ground / terrain culling, runs 9-20, 2026-11-24
Hypotheses refuted one by one (L152-290): root SRV cap (run 11); depth pyramid occlusion (run 15, pyramid is zero over the ground, far in reverse-Z); async compute and transfer queues off, lodScale, smallCullThreshold (run 16-17: one dump with ground proved nothing, retracted); ray-traced ground (sr_tracing is reflections); dropped pipelines (415 of about 417 drops a frame were the intended off ray-tracing builder stages, run C). The fork's own meshlet-culling view fix drew the ground (run 21, L298-301).
### F5. Ray tracing builder shaders
- All 52 BVH-builder shaders skipped (runs 9-11); the title still runs. Ray tracing is off in the fork's default settings (run 24).

## G. Other levers

- **Frame generation and upscaling (runs 39-40, 2026-11-26):** FSR 3 fallback context worked; lsfg-vk 4x; "Real fps same" (L1018-1025). The frame is CPU-bound. lsfg-vk remains enabled in every run since run 40; a run with it off was never made (L1491).
- **Series S profile:** never run here on our line (L1491). The 7900XTX author reports it not worth it (`findings.md`). Run 58 used Series S but was black and unmeasured.
- **Face rendering guess:** VICTORY_RDNA_FLOAT as cause of missing faces was retracted in run 25 (faces render with it on, L798-799). Face animation port (fxceless 58de9bf) half-works (runs 35-37): teeth right, skin wrong; the 16-bit table-view path of 65 neural-network-op compute shaders is implicated; format-load halves ruled out (run 37, L976-996). Not memory-design related; listed so it is not chased as a memory bug.
- **Descriptor slot exhaustion:** follows scene load (7,000+ draws), not COPY_BESIDE (run 28, L864-865).

## H. Community forks tried (2026-11-27, runs 38-40, 58-60)

| Fork | What was done | Result |
|---|---|---|
| Belobug `a-publier` (cd8dfc0) | run 38 plain | frame 115.2 ms at 3,500-5,500 draws against 83.5 (run 33): same place as the first run 25; gap is our own edits (L1015-1020) |
| kroeeee Linux/Proton fork | run 58, unchanged, release, Series S, ports 1/2/5/6/7 + COPY_COMPARE | black for the first minutes in two starts; then a picture with draws dropped while pipelines were made; its tree lacks the null-blob library fix; no frame time taken (L1505-1506) |
| kroeeee's six commits on our tree | run 59, with absent-region cache by hand | 132-156 ms vs control 169-195 (same window); machine state drifted; inconclusive as above (L1507-1522) |
| breakwater, Legendary, Ortomanic linux-mix, nativ64, victory-proton, victory-memory-stack | cloned, not run | nothing measured; nativ64 is a separate native Linux rewrite (memory `community-linux-forks.md`) |
| xcl (separate Rust project) | read only | the title: menus at 30 fps, gameplay not reached; not a Linux target (L53-64) |
| DexNom runtime | ports taken in run S | works; windows-only claims in its README are sourced, not measured (L610-622) |
| AnyXboxX | read | same engine line as ours; no new mechanism (L1413-1427) |
| avatarmanz 7900XTX fork | became the base (run 24) | about 2x faster than run V on Proton (L718-738) |

## What this list says for a new design

1. Do not rely on host-pointer import of many small pieces, or on any CPU-side polling of large memory sets.
2. Do not expect a lane-only or title-thread-only change to move the frame unless it shortens what the pacing thread does.
3. Address-space-changing calls from many threads are the expensive primitive under Wine. Doc 03 has the measurements.
4. Whole-frame null results were mostly measured against about 6 ms of phase noise (run 49, L1211). Use same-run A/B with at least five phases a side.
