# 01. Where the frame goes (old design, this machine)

This document records the measured anatomy of a frame in the old emulator (VIctory and its forks, running the Windows build under Wine/Proton). It is a baseline for the new design: it says what the old design spent time on, so the new one can show what it removed.

Source for everything below is `<work>/NOTES.md` (snapshot of 2026-11-28, 1,552 lines) unless another file is named. References look like "Run 53 (L1307)": the heading and the line where it starts. Run numbers are the project's own; letters (run Q, T, V) are older runs of 2026-11-25 and are explained where they appear.

## The machine and the stack

| Item | Value | Source |
|---|---|---|
| GPU | Measured 2026-11-28 by `vulkaninfo` on this machine: device name "AMD Radeon RX 6800 (RADV NAVI21)", driver radv, Mesa 26.2.5-arch1.1, 15.98 GiB device-local heap (`/sys/class/drm/card1/device/mem_info_vram_total` = 17,163,091,968 bytes). The recorded Wine device name is "Radeon RX 6800/6800 XT / 6900 XT" (Wine was not rerun for the review). The notes call it "RX 6800 XT" in NOTES.md L37 and "RX 6800" in L503 and L1526, so the notes disagree with themselves. Which model it is is not decided here; the chip family is Navi 21. Other docs that say "RX 6800 XT" repeat the notes. | `vulkaninfo`; NOTES.md L37, L503, L1526 |
| CPU | Ryzen 5 5600X, 6 cores / 12 threads, 31 GB RAM | NOTES.md L331-332 (run 24b), L1029 |
| Kernel | Linux 7.2.15 | NOTES.md L1081 |
| Wine | system Wine 11.20; from run V (2026-11-25) a patched wineserver with an indexed view list | NOTES.md L698-709 |
| D3D12 | vkd3d-proton master ec20719 built by hand with dxil-spirv 694cc67 (fixes a recursion crash), DXVK for DXGI | NOTES.md L397-419, L452 |
| Title storage | game dump on a rotational disk until 2026-11-26, then NVMe | NOTES.md L710-716, L771 |

The game is an Xbox Series title. "Draws a frame" below means the log's count of draws the emulator replayed, which is the load measure all runs use. Scenes differ from run to run, so numbers are only comparable at equal draw counts (NOTES.md L599, framelog_compare method).

## Two reference scenes

- **Boat scene**: steady gameplay on a boat, 3,874-4,079 draws a frame. Cross-run comparisons here are good to about 1 ms (Run 33, L938).
- **Mission-1 checkpoint spot**: a saved checkpoint, 5,200-6,500 draws a frame (median about 5,740-5,850). Baseline for runs 41-57 (Runs 41/42, L1037; STATE AT CHECKPOINT, L1468).

## How the frame time moved across runs

Medians of frame time. Different scenes unless "at spot" is said. This is a progress record, not a controlled comparison.

| Run / date | What it was | Frame | Source |
|---|---|---|---|
| Run 3-4, 2026-11-24 | first Wine runs of upstream PR #994 | 1.5-6.6 s (run 4); 0.2-1.1 fps (PoC); copies 1.9-3.2 s a frame at 335-398 MB | L84-86, L118-120 |
| Run 21, 2026-11-24 night | fxceless fork under Proton | 0.1-0.5 fps; up to 8.4 s a frame; 666 ms at 1,317 draws | L293, L351 |
| Run 22-23, 2026-11-25 | fork, in-place import switch on | 1,164 ms (1,250 draws); 1,029 ms (3,898 draws) | L309-314 |
| Run 26b, 2026-11-25 | fork, in-place off, best settings | 725 ms at 2,647 draws; 742 ms at 4,996 | L341 |
| Run 27, 2026-11-25 | after a word-wise compare replaced memcmp | 190-280 ms at 1,075-1,283 draws; 703-745 ms at about 7,000 | L349-355 |
| Run Q, 2026-11-25 | fork + copy queue + in-place reads and writes | median 310 ms (all frames); 383 ms at 3,500-5,000 draws | L497-499 |
| Run S, 2026-11-25 | + DexNom ports (range lock, precise write tracking) | median 255 ms; 332 ms at 5,000+ | L647-649 |
| Run T, 2026-11-25 | + parallel GPU page hash | median 189 ms; 252 ms at 5,000+ | L662-665 |
| Run V, 2026-11-25 | + indexed wineserver | 5.10 fps; 212 ms at 3,500-5,000; 239 ms at 5,000+ | L704-708 |
| Run 24, 2026-11-26 | avatarmanz 7900XTX fork on Proton (new base) | 52 ms at 0-1,000; 71 ms at 2,000-3,500; 103 ms at 3,500-5,000; 116 ms at 5,000+ | L726-730 |
| Run 25, 2026-11-26 | next tip of that fork | 108-170 ms by draw bucket; scenes not matched, cause of slowdown unmeasured | L801-806 |
| Run 33, 2026-11-26 | + STORE_BESIDE and HELD_BY_XMEM defaults, boat | 83.5 ms at 3,874 draws | L935-938 |
| Run 51, 2026-11-27 | same tree, checkpoint spot | 115.1 ms at 5,743 draws | L1272-1275 |
| Run 53, 2026-11-27 | + card buffers from 1 MiB | 98.9 ms at 5,692 draws (p90 133.2, did not move) | L1307-1320 |
| Run 57, 2026-11-27 | baseline from then on | 98.0 ms at 5,850 draws | L1456-1459 |

For comparison, the same engine line on a Windows PC (author's figures, sourced from an upstream issue and not measured here): about 37 ms at 5,000-7,000 draws with refresh work of about 4 ms on the pacing thread, against 99 ms and 41 ms here (NOTES.md L1417-1421, "AnyXboxX #529"). The 7900XTX fork author's own Windows document gives a 55 ms frame on the water with the title needing 33 ms (`docs/findings.md` in an earlier private VIctory tree).

## Which thread paces the frame

The submitting thread, named `victory-submit` under Wine and called "the lane" in the notes, paces the frame. Evidence:

- Probe of run 49 (2026-11-27; in the run 57 log the lane idle time is 2.00 ms a frame, 2 % of the frame): the lane was idle 0.00 ms a frame; it spent 116.4 ms in 16 submissions out of a 113-131 ms frame; presents took 0.2 ms (L1212-1214, L1229-1230).
- Run 51 repeated this with finer probe points: lane idle 0.00 ms, 113.6 ms in 16 submissions, present 0.3 ms, ExecuteCommandLists 0.26 ms in 43 calls (L1275-1279).
- Analysis of 2026-11-27 (memory file `frame-pacer-analysis-1127.md`): the lane's busy wall time was 0.92-1.07 of the frame in 14 of 15 logs at 5,500+ draws. Changes made on the lane pass through to the frame at about 0.8 to 1. This replaced an earlier "throughput wall" reading, which was retracted.
- The title is not the pacer: it waits at Present for 30-45 % of the frame (memory file; Run 55, L1385-1388). Title threads burn a flat 2.7-3.1 CPU-seconds a second whatever the frame rate (a guess about why: unmeasured).

### The lane's frame, by stage (run 51, checkpoint spot, ms a frame, medians; L1276-1280)

| Stage | ms |
|---|---|
| Refresh flush (re-copy of title memory into host copies; write watch and guards) | 45.0 |
| Snapshots (copies kept to compare shader writes against) | 15.6 |
| Asking the write watch | 8.3 |
| Steps of the command lists | 8.3 |
| Copies inside card memory | 8.0 |
| Card steps | 7.4 |
| Heap (descriptor) records | 7.0 |
| Title bytes under shader writes in flight | 5.8 |
| Front planning, flight records, gather, entry/lock, flight waits, send | 2.8, 1.8, 1.1, 1.0, 0.5, 0.4 |
| Total | 113.1 |

Inside that, `shadow::wide` (the refresh work spread over helper threads) was 68.4 ms on the lane: 58.2 ms its own share, 10.0 ms waiting for helpers. Of the lane's 113 ms, about 58 ms computing, 23 ms runnable but not on a CPU, 36 ms asleep (lanesnap, 80 s; L1288-1290).

After run 53 (card buffers of 1 MiB and up kept in video memory) the stages moved: snapshots 15.6 to 3.7, refresh flush 45.0 to 41.2, lane submissions 113.6 to 95.4 (L1311-1316). This is the one clear win of 2026-11-27.

## Per-frame counts at the checkpoint spot

All per frame, around 5,700-5,900 draws, runs 51-57 unless noted.

### Calls and recording

| Count | Value | Source |
|---|---|---|
| Command-list calls a frame, this machine | Measured in the run 57 log (line "list calls translated by threads of ours per frame"): 47,600 and 52,863 in two windows at 5,850 draws; 79,922 and 83,325 in windows at about 11,600 draws (a cinematic camera, 18:22:06 and 18:22:07). The earlier figure "about 55,500" came from a memory note, not from NOTES.md (L1253 does not hold it) | run 57 log; memory `frame-pacer-analysis-1127.md` |
| Command-list calls a frame, author's PC, water scene | 36,000, 230 ms of work over 8 threads; 67,000 and 430 ms in a street chase | `docs/findings.md` in an earlier private VIctory tree |
| Draw call spans, 8 list threads, run 49 | "prepare" 269.8 ms wall for 5,982 draws (bind 263.6) | L1217 |
| CPU time of the list-recording threads (run 51) | slot loops 177.6 ms, readable 92.5, setup/reuse 53.2, dynamic slots 15.5, hash 5.6, lookup 1.5, summed wall over threads | L1285-1287 |
| Host calls inside list translation | about 15 ms of about 270 ms | L1232-1233 |
| ExecuteCommandLists to the host | 43 calls, 0.26 ms | L1279 |

The list threads' time is table building, not host API calls (Run 49, L1232-1233).

### Descriptor table lookups

| Count | Value | Source |
|---|---|---|
| Tables asked / made | 18,549-18,882 asked, 11,033-11,301 made a frame | L1218, L1286 |
| Slots | 99,103 a frame, 9.0 per made table | L1286 |
| Views copied / constant views / buffer views | 137,617 in 5.9 ms / 23,328 in 3.8 ms / 23,024 in 5.8 ms | L1218-1219 |
| Dynamic slot exhaustion | "no free dynamic descriptor slots" appeared at 7,000-9,100 draws in run 27 (n=148 then 181 in run 28 at 8,032 draws); the fork's heap holds 2,097,152 views | L848-849, L864-865, L381 |
| Descriptor heap sync, early fork (run 9376fd6 era) | 43-58 ms a frame, 290-376 pages of 64 KiB, one ReadProcessMemory each | L440-441 |
| Author's PC | 400,000 slots looked at, 40,000 mirrored a frame, most empty | `findings.md` |

### Copies each way

Terms are defined in the README glossary. Title memory is the Windows process's own memory where the title's code runs. The "card" is the host GPU.

| Direction / purpose | Value | Source |
|---|---|---|
| Title memory to card: bytes referenced by refresh | about 20,700-26,000 MB of ranges looked at a frame, of which 99.3 % unchanged | L887-889, L1195-1196 |
| Written 4 KiB pages found by the write watch | 5,000-10,500 pages a frame (20-41 MB) | L888-889 |
| Pages taken (copied) | plain 5.9 ms / 20.2 MB, landed 10.3 ms / 28.3 MB (2.7-3.4 GB/s), run 33 | L942-943 |
| Refreshes done / no-ops | about 2,236-2,283 really done costing 83.5-84.9 ms summed over threads (37 us each); 5,300-5,880 told "nothing new" in about 6-7 ms | L1064-1076 |
| Snapshots | 104.5-106 MB a frame, 107 jobs, 14.0 ms on the lane, about 2.4 GB/s per thread | L942, L1075-1076 |
| Shader writes looked for on the CPU (compare) | about 131 MB a frame; 28.3 MB after run 53 | L1317-1318 |
| Card to title memory: copy-back | run N (2026-11-25): 104.7 ms / 17.85 MB, about 170 MB/s; run Q: 128 ms; run S: 95 ms; run 59 era: 30-72 ms | L455, L649-650, L1511-1515 |
| Card buffers (run 53) | 102 copies of 1,021 MB; 42.8 MB sent up and 1,090 pieces fetched (70.4 MB) a frame; 15.7 ms waiting for the card; card memory 11,825 of 13,683 MB | L1318-1319 |
| Bulk copy speed | 2.4-3.4 GB/s per thread; a guess that buffers lived in mapped video memory was refuted by run 34 (L956-957) | L943-946 |

Copy-back time was shown not to be the write itself (run P, L485-489) nor the fetch from video memory (run 24b, L328: 0.0 ms).

### Write tracking and protection changes (guards)

The title writes memory the card must see. The old design made blocks of 64 KiB read-only ("guards") and caught the title's write fault.

| Count | Value | Source |
|---|---|---|
| Guard askings a frame | 1,190 over 67,500 blocks (4.2 GB); 93 % find nothing written; 815 ranges asked every frame, 509 never written in 40 frames | L1391 |
| Blocks made read-only a frame | 262 (run 26), 534 (run 45) | L824, L1075 |
| Protection changes a frame | about 1,000, about 33 ms in all (all threads); 135 whole-range changes in run 49 plus 2.2 that fell back to blocks | L1451, L1220 |
| Faults that open a block (title threads) | 334-392 a frame in the fault books of run 54; 366 in run 51, costing 75.4 ms summed (guards wait 43.2, VirtualProtect 13.8, rest 19.5) | L1325-1328, L1283-1284 |
| Cost per opening fault | about 230 us on a title thread against 8-20 us in a quiet test process | L1230-1231 |
| Stores handled "beside" the guards (decoded and applied without opening a block) | 1,876-2,275 a frame in about 2 ms | L1216, L1284 |
| Concentration | 50 % of opening faults come from 7 instruction sites, 80 % from 20-23, 90 % from 41-48 | L1330 |
| Waits for the guards' lock | 24.0-29.7 ms summed over threads | L1075, L1282 |

Fault cost on the title's threads is off the critical path because the title is not the pacer (Run 55, L1385-1388).

### Mappings, unmaps, remaps (page mapping calls)

| Count | Value | Source |
|---|---|---|
| Title maps and unmaps a frame, normal | 1-10 remap calls, 2-9 ms (run N usual frames); 49 maps + 53 unmaps in 7.0 ms (run 49); 54 + 58 in 7 ms | L465, L1220, L1451 |
| Long frames | about 780-1,030 remap calls, mean 332-390 ms, 0.4-1.3 ms a call; worst frame 6,660 ms with 4,736 calls | L463-467, L501-502 |
| Cutscene bursts | 8,600-12,700 remap calls and 6.6-10.7 s of remapping per 30 s (run T) | L671-672 |
| Cost per remap over a run | grew from 0.09 to 0.5-1.6 ms under stock Wine; flat at 0.03-0.06 ms with the indexed wineserver | L686-687, L704-709 |
| Allocator blocks of 64 KiB-1 MiB | about 190 a frame, 28.5 MB, 7.5 ms in the allocator (40 us each) | L1459-1463 |
| Live mappings in the game process | 32,800-43,400 (`vm.max_map_count` is 1,048,576) | L691-692 |
| xmem placeholder blocks | about 786,000 | L916-917 |

### GPU time

| Count | Value | Source |
|---|---|---|
| Card busy | 39-57 % of the frame depending on run (45 % at 3,500-5,000 draws in run 27; 57 % in run 33); 24-28 % in run 34; in the run 57 log "about 47 % busy" and "about 53 % busy" at 5,850 draws and "about 39 %" and "about 33 %" at about 11,600 draws (the card's clock counts time with work of ours queued, so it includes our own hash, compare and copy passes) | L937, L953; run 57 log; handoff table (the old cite L1038 is not about this) |
| Title's own GPU work | about 57-88 ms a frame (run Q ~59, run S 88, run T 79) | L497, L650, L665 |
| Our own GPU hash and compare | 83-99 ms (run Q) down to 12 ms after the parallel page hash (run T) | L497, L665 |
| Card idle behind the lane | 36-44 ms (runs 32-33) | L916, L938 |
| Frame 6972 capture (run 15, 2026-11-24) | 114,445 events: 4,454 mesh draws (3,732 indirect), 621 plain draws, 7,419 dispatches | L220-221 |
| Early PoC | GPU about 50 ms a frame against 1.9-3.2 s of copies | L86 |

In the runs read from run T on, the card was not the pacer: the card clock shows it with nothing of ours queued for about 45 to 60 ms of a 98 ms frame at 5,850 draws (run 57 log), most of that while the submitting thread was working. By that count the card is 47 to 53 % busy at 5,850 draws (roughly 45 to 52 ms of a 98 ms frame), not 4 to 5 ms. Part of that busy time is the old design's own passes. The only "card about 10 % busy" figure in the notes is the Windows machine in issue #529 (NOTES.md L1419-1420), a different GPU and CPU.

## CPU supply

- Whole process 590-670 ms of user CPU a frame, about 6 of 12 hardware threads (run 26, L827-829). Game threads ran about 8 s a second on a CPU and queued about 7.5 s a second (runs 40-45).
- Title: 58 `title-main` threads, 8 workers sharing one affinity mask on CPUs 0-7 (Run 38-40, L1033; run 49, L1224-1225). Title threads take 17,260 minor faults a second (L1034).
- TLB shootdown interrupts about 10,000-12,000 a frame (run 49-50, L1223, L1241).
- Refresh work grows with the size of the ranges bounded, not with bytes written (L888-889).

## What this says about a new design (measured facts only)

1. About 40 % of the lane's frame is the refresh flush, and most of the rest is the same kind of work (snapshots, asking, card copies, heap records, bytes under flights). All of it exists because title memory and card memory are separate copies. Ceiling run R (L559-571) removed it (picture broken) and reached 114 ms median against 310 for run Q at equal load, so the machinery was worth up to 2-3x at that time.
2. Recording itself was not the cost: ExecuteCommandLists took 0.26 ms; list threads' time was descriptor table building.
3. Address-space calls (protection changes, maps, unmaps, allocator commits) were the expensive primitive under Wine. See doc 03.
