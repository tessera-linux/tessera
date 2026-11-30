# pool-scale: does the pool hold at the title's size (about 10 GiB, 168,000 pages)?

Run on 2026-11-28: RX 6800 (RADV NAVI21), Mesa 26.2.5, kernel 7.2.15, native Linux. `max_map_count` = 1,048,576
(`cat /proc/sys/vm/max_map_count`). Other programs were running (MemAvailable 15 GiB at the start of the E run, 17.9 GiB at the D run).

## Commands

```
export OUT="$(mktemp -d)"
./build.sh                     # gcc -O2 pool_scale.c -lvulkan -lpthread
"$OUT/pool_scale" E 10240             # class E (host-visible+cached, not device-local), 10 GiB = 163,840 pages
"$OUT/pool_scale" D 9216              # class D (device-local+host-visible), 9 GiB = 147,456 pages
```

D was 9 GiB, not 10, because the limit "12 GiB minus vram in use" left 9.9 GiB (vram_used was 2.17 GiB, and the
program also puts a 256 MiB device-local target in video memory). The program refuses to start if total + 4 GiB exceeds
MemAvailable (E) or total + vram_used exceeds 12 GiB (D). Nothing swapped (Swap line of `free -g` stayed 0 used before the runs; not
re-read during them).

## Results (measured; timings as three values or mean/p50/p99/max over n)

a) Allocation
- One `vkAllocateMemory` of 10,240 MiB of type E: VK_SUCCESS, although `maxMemoryAllocationSize` = 0xfffffffc (4 GiB - 4): the driver does not enforce it.
  One of 9,216 MiB of type D: VK_SUCCESS. So the "largest single" and "several of that size" steps were not needed (no chunking was used).
- `vkGetMemoryFdKHR` as dma-buf on the whole 10 GiB (E) and 9 GiB (D) allocation: VK_SUCCESS; `mmap` of the whole dma-buf (10,737,418,240 and
  9,663,676,416 bytes) ok, first and last byte written.
- A 10 GiB (9 GiB) buffer created and bound to it, over the reported `maxBufferSize` (0xfffffffc): accepted, and used for the copy tests below.
- VK_EXT_memory_budget present. Before: system heap budget 15,880 MiB, usage 0; device heap budget 14,202 MiB, usage 0. After the E allocation:
  system usage 10,240 MiB (MemAvailable 15,199 -> 7,326 MiB). After the D allocation: device usage 9,216 MiB (vram_used 2,168 -> 11,384 MiB).

b) All pages mapped as 64 KiB pieces in shuffled order (MAP_FIXED, MAP_SHARED, on a PROT_NONE reservation)
| | E, 163,840 pieces | D, 147,456 pieces |
|---|---|---|
| mmap failures | 0 | 0 |
| total time, 3 rounds | 0.453 / 0.449 / 0.448 s | 0.407 / 0.400 / 0.396 s |
| per mapping | 2.76 / 2.74 / 2.74 us | 2.76 / 2.71 / 2.68 us |
| kernel time per mapping | 2.42 / 2.42 / 2.46 us | 2.49 / 2.36 / 2.42 us |
| lines in /proc/self/maps after | 164,072 | 147,689 (about 15% of max_map_count) |
| VmRSS before / after mapping / after touching | 32 / 32 / 32 MiB | 33 / 33 / 33 MiB |
| VmPTE before / after mapping / after touching one word per piece | 308 / 308 / 20,828 KiB | 304 / 304 / 18,772 KiB |
| first touch of one word per piece | 4.77 us (kernel 0.734 s total) | 6.10 us (kernel 0.861 s total) |
| then one 8-byte write to every 4 KiB page | 0.130 s, kernel 0.000 s | 0.642 s, kernel 0.001 s |

Reading: mapping does not populate page tables; the first touch populates them, and one touch of a 64 KiB piece populates the whole
piece (the later 4 KiB touches took no kernel time and VmPTE did not grow). VmRSS does not count these mappings (it stayed at 32 MiB).
Page tables are about 20 MiB for 10 GiB. Why one fault covers 64 KiB was not investigated (guess: the driver's fault handler maps
a run of pages).

c) With all pieces mapped and touched (control: the same copy before any piece was mapped, same process)
| | E | D |
|---|---|---|
| submission copying 64 KiB, before mapping (us, 3 runs of 2000) | 53.3 / 42.1 / 42.3 | 45.1 / 44.5 / 44.6 |
| same, all pieces mapped | 44.6 / 42.5 / 42.9 | 43.7 / 44.5 / 44.2 |
| one more mmap (n=1000, three runs), mean | 3.42 / 3.09 / 3.21 us | 3.56 / 3.17 / 3.14 us |
| munmap of a random piece (n=10,000 x3), mean | 3.54 / 3.46 / 3.49 us | 3.81 / 3.58 / 3.52 us |
| remap mmap of it, mean | 1.97 / 1.91 / 1.91 us | 1.92 / 1.82 / 1.77 us |
| first touch after remap, mean | 4.69 / 4.69 / 4.78 us | 5.98 / 5.86 / 5.90 us |
| burst of 4000 distinct pieces: munmap then remap, per piece | 3.42, 3.13, 3.10 then 2.21, 2.09, 2.10 us | 3.34, 3.12, 3.12 then 2.04, 2.08, 2.01 us |
| mprotect to read-only, mean (p50 / p99) of 10,000 | 2.06 (2.19 / 2.75), 2.09, 2.12 us | 2.04 (2.19 / 2.85), 2.02, 2.03 us |
| mprotect back to rw, mean | 1.95, 2.00, 2.02 us | 1.93, 1.93, 1.93 us |
| same, second thread doing munmap+mmap churn on the other half | to ro 5.16 / 5.35 / 5.14 us; back 4.52 / 4.47 / 4.23 | to ro 5.60 / 5.03 / 4.96 us; back 4.90 / 4.26 / 3.95 |
| churn thread rate during that | 100,910 / 101,514 / 104,294 pairs/s | 94,455 / 106,951 / 111,665 pairs/s |

Worst single calls (max of 10,000): mprotect alone up to 127 us (E) and 152 us (D); with churn up to 193 us (E) and 682 us (D).
A single smaller E run (1 GiB, 16,384 pieces, not in the table, in the scratchpad) gave 1.1 us per mprotect alone: the mprotect cost
grows with pool size (1 GiB 1.1 us, 10 GiB 2.0 us), as do mapping (2.5 -> 2.76 us) and the other numbers slightly.

e) Free
- E: MemAvailable 7,694 -> 17,876 MiB, MemFree 1,351 -> 11,532 MiB, VmPTE back to 312 KiB, maps lines back to 231, heap usage 0.
- D: vram_used 11,650 -> 2,178 MiB (before the run 2,168), device heap usage 0.
- MemAvailable at the end of the E run (17.9 GiB) is higher than at its start (15.2 GiB); other processes changed in between (not controlled).

## What this means

- The pool holds at the title's size on this machine: a single 10 GiB exported allocation works for class E (and 9 GiB for class D;
  10 GiB of D was not tried because of the video-memory limit set for this test), the dma-buf maps whole, and 160,000 64 KiB pieces
  map in about 0.45 s total with no failure, 164,000 VMAs (1/6 of max_map_count, which is 1,048,576 here; a default of 65,530 would
  NOT hold, so the pool needs the sysctl raised or pieces merged when adjacent).
- Per-submission cost with all pieces mapped is unchanged (43-45 us).
- Map and unmap are 2-3.5 us each, matching the title's rate (54 maps and 58 unmaps a frame is about 0.3 ms; a 4000 burst is about 12 + 8 ms).
- mprotect, the old design's expensive primitive, costs about 2 us alone (so 10,000 are 20 ms) and about 4.5-5.5 us with a map/unmap thread on
  another part of the pool, with a tail up to 0.7 ms. Not a bottleneck at these counts; it does take the process-wide mmap lock, as the
  contention numbers show.
- Memory returns on free.
- Limits: one machine and one run set; the pool is untouched by the GPU during the timings except the 64 KiB copy test; whether the kernel
  or other programs squeeze system memory when 10 GiB of E is pinned alongside a game's own use is not measured.

## Raw output

### E 10240
```
class E (host-visible + cached, not device-local), total 10240 MiB = 163840 pages
max_map_count: 1048576
device: AMD Radeon RX 6800 (RADV NAVI21); maxMemoryAllocationSize = 0xfffffffc (4294967292 bytes), maxBufferSize = 0xfffffffc, maxMemoryAllocationCount = 4294967295
  [start] MemAvailable 15199 MiB, MemFree 3019 MiB, vram_used 2165 MiB | process: VmRSS 29 MiB, RssShmem 0 MiB, VmPTE 300 KiB, VmSize 381 MiB, maps lines 226
  [start] heap 0 (system): size 16003 MiB, budget 15880 MiB, usage 0 MiB
  [start] heap 1 (device-local): size 16368 MiB, budget 14202 MiB, usage 0 MiB

a) memory type 5
  one allocation of 10240 MiB: vkAllocateMemory = 0
  [allocated] MemAvailable 7326 MiB, MemFree 510 MiB, vram_used 2196 MiB | process: VmRSS 29 MiB, RssShmem 0 MiB, VmPTE 300 KiB, VmSize 381 MiB, maps lines 226
  [allocated] heap 0 (system): size 16003 MiB, budget 15878 MiB, usage 10240 MiB
  [allocated] heap 1 (device-local): size 16368 MiB, budget 14171 MiB, usage 0 MiB
  chunk 0 export as dma-buf: vkGetMemoryFdKHR = 0, fd 3
    mmap of the whole chunk (10737418240 bytes): ok
  submit test buffers: pool chunk 0 as a 10737418240-byte transfer buffer, 256 MiB device-local target (type 0)

c0) a submission copying 64 KiB out of the pool buffer, NO pieces mapped yet (us each, 3 runs of 2000): 53.3 42.1 42.3 

b) map all 163840 pages of 64 KiB, shuffled
  [before mapping] MemAvailable 7367 MiB, MemFree 551 MiB, vram_used 2452 MiB | process: VmRSS 32 MiB, RssShmem 0 MiB, VmPTE 308 KiB, VmSize 10880 MiB, maps lines 232
  round 1: 163840 mmaps, 0 failed: total 0.453 s, 2.76 us each, kernel time 0.396 s (2.42 us each)
  [after mapping, untouched] MemAvailable 7372 MiB, MemFree 588 MiB, vram_used 2450 MiB | process: VmRSS 32 MiB, RssShmem 0 MiB, VmPTE 308 KiB, VmSize 10880 MiB, maps lines 164072
  round 2: 163840 mmaps, 0 failed: total 0.449 s, 2.74 us each, kernel time 0.397 s (2.42 us each)
  round 3: 163840 mmaps, 0 failed: total 0.448 s, 2.74 us each, kernel time 0.403 s (2.46 us each)
  [after round 3] MemAvailable 7420 MiB, MemFree 640 MiB, vram_used 2450 MiB | process: VmRSS 32 MiB, RssShmem 0 MiB, VmPTE 308 KiB, VmSize 10880 MiB, maps lines 164072
  first touch of one word per 64 KiB piece: 0.781 s, 4.77 us each, kernel 0.734 s
  [after touching one word per piece] MemAvailable 7552 MiB, MemFree 1142 MiB, vram_used 2451 MiB | process: VmRSS 32 MiB, RssShmem 0 MiB, VmPTE 20828 KiB, VmSize 10880 MiB, maps lines 164072
  then one 8-byte write to every 4 KiB page of every piece (10240 MiB spanned): 0.130 s, kernel 0.000 s
  [after touching every 4 KiB] MemAvailable 7590 MiB, MemFree 1181 MiB, vram_used 2451 MiB | process: VmRSS 32 MiB, RssShmem 0 MiB, VmPTE 20828 KiB, VmSize 10880 MiB, maps lines 164072

c) with all 163840 pieces mapped and touched
  a submission copying 64 KiB out of the pool buffer (us each, 3 runs of 2000): 44.6 42.5 42.9 
  one more mmap (extra slot, random piece):  mean 3.42 p50 3.11 p99 6.99 max 20.9 us (n=1000)
  one more mmap (extra slot, random piece):  mean 3.09 p50 2.83 p99 5.94 max 8.8 us (n=1000)
  one more mmap (extra slot, random piece):  mean 3.21 p50 2.93 p99 6.58 max 18.3 us (n=1000)
  10,000 random pieces, rep 1: munmap mean 3.54 p50 3.34 p99 6.59 max 38.5 us (n=10000); remap mmap mean 1.97 p50 1.91 p99 2.78 max 35.1 us (n=10000); first touch after remap mean 4.69 p50 4.59 p99 6.96 max 36.3 us (n=10000)
  10,000 random pieces, rep 2: munmap mean 3.46 p50 3.27 p99 6.17 max 36.5 us (n=10000); remap mmap mean 1.91 p50 1.85 p99 2.63 max 35.4 us (n=10000); first touch after remap mean 4.69 p50 4.59 p99 6.02 max 38.2 us (n=10000)
  10,000 random pieces, rep 3: munmap mean 3.49 p50 3.28 p99 6.48 max 36.2 us (n=10000); remap mmap mean 1.91 p50 1.83 p99 2.79 max 33.3 us (n=10000); first touch after remap mean 4.78 p50 4.67 p99 6.05 max 38.6 us (n=10000)
  burst of 4000 (rep 1): munmap 13.7 ms total (3.42 us each), remap 8.8 ms total (2.21 us each)
  burst of 4000 (rep 2): munmap 12.5 ms total (3.13 us each), remap 8.4 ms total (2.09 us each)
  burst of 4000 (rep 3): munmap 12.4 ms total (3.10 us each), remap 8.4 ms total (2.10 us each)
  mprotect, 10,000 pieces each way, alone, rep 1: to read-only mean 2.06 p50 2.19 p99 2.75 max 60.4 us (n=10000); back to rw mean 1.95 p50 2.13 p99 2.44 max 127.2 us (n=10000)
  mprotect, 10,000 pieces each way, alone, rep 2: to read-only mean 2.09 p50 2.19 p99 3.06 max 52.9 us (n=10000); back to rw mean 2.00 p50 2.13 p99 2.79 max 66.4 us (n=10000)
  mprotect, 10,000 pieces each way, alone, rep 3: to read-only mean 2.12 p50 2.18 p99 3.40 max 36.2 us (n=10000); back to rw mean 2.02 p50 2.12 p99 3.07 max 48.7 us (n=10000)
  mprotect, 10,000 pieces each way, with a thread doing munmap+mmap churn on the other half, rep 1: to read-only mean 5.16 p50 4.74 p99 9.08 max 158.5 us (n=10000); back to rw mean 4.52 p50 4.18 p99 8.48 max 74.0 us (n=10000); churn thread did 9792 munmap+mmap pairs in 0.10 s (100910 pairs/s)
  mprotect, 10,000 pieces each way, with a thread doing munmap+mmap churn on the other half, rep 2: to read-only mean 5.35 p50 4.88 p99 9.56 max 192.6 us (n=10000); back to rw mean 4.47 p50 4.27 p99 8.20 max 53.4 us (n=10000); churn thread did 9988 munmap+mmap pairs in 0.10 s (101514 pairs/s)
  mprotect, 10,000 pieces each way, with a thread doing munmap+mmap churn on the other half, rep 3: to read-only mean 5.14 p50 4.69 p99 8.91 max 38.8 us (n=10000); back to rw mean 4.23 p50 4.17 p99 7.89 max 48.0 us (n=10000); churn thread did 9800 munmap+mmap pairs in 0.09 s (104294 pairs/s)
  [end of tests] MemAvailable 7694 MiB, MemFree 1351 MiB, vram_used 2453 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 19344 KiB, VmSize 10888 MiB, maps lines 167072

e) free everything
  [after free] MemAvailable 17876 MiB, MemFree 11532 MiB, vram_used 2180 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 312 KiB, VmSize 392 MiB, maps lines 231
  [after free] heap 0 (system): size 16003 MiB, budget 15874 MiB, usage 0 MiB
  [after free] heap 1 (device-local): size 16368 MiB, budget 14187 MiB, usage 0 MiB
```

### D 9216
```
class D (device-local + host-visible), total 9216 MiB = 147456 pages
max_map_count: 1048576
device: AMD Radeon RX 6800 (RADV NAVI21); maxMemoryAllocationSize = 0xfffffffc (4294967292 bytes), maxBufferSize = 0xfffffffc, maxMemoryAllocationCount = 4294967295
  [start] MemAvailable 17979 MiB, MemFree 11617 MiB, vram_used 2168 MiB | process: VmRSS 29 MiB, RssShmem 0 MiB, VmPTE 300 KiB, VmSize 381 MiB, maps lines 226
  [start] heap 0 (system): size 16003 MiB, budget 15874 MiB, usage 0 MiB
  [start] heap 1 (device-local): size 16368 MiB, budget 14199 MiB, usage 0 MiB

a) memory type 3
  one allocation of 9216 MiB: vkAllocateMemory = 0
  [allocated] MemAvailable 17979 MiB, MemFree 11617 MiB, vram_used 11384 MiB | process: VmRSS 29 MiB, RssShmem 0 MiB, VmPTE 300 KiB, VmSize 381 MiB, maps lines 226
  [allocated] heap 0 (system): size 16003 MiB, budget 15874 MiB, usage 0 MiB
  [allocated] heap 1 (device-local): size 16368 MiB, budget 14199 MiB, usage 9216 MiB
  chunk 0 export as dma-buf: vkGetMemoryFdKHR = 0, fd 3
    mmap of the whole chunk (9663676416 bytes): ok
  submit test buffers: pool chunk 0 as a 9663676416-byte transfer buffer, 256 MiB device-local target (type 0)

c0) a submission copying 64 KiB out of the pool buffer, NO pieces mapped yet (us each, 3 runs of 2000): 45.1 44.5 44.6 

b) map all 147456 pages of 64 KiB, shuffled
  [before mapping] MemAvailable 17975 MiB, MemFree 11613 MiB, vram_used 11641 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 304 KiB, VmSize 9857 MiB, maps lines 233
  round 1: 147456 mmaps, 0 failed: total 0.407 s, 2.76 us each, kernel time 0.367 s (2.49 us each)
  [after mapping, untouched] MemAvailable 17954 MiB, MemFree 11585 MiB, vram_used 11641 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 304 KiB, VmSize 9857 MiB, maps lines 147689
  round 2: 147456 mmaps, 0 failed: total 0.400 s, 2.71 us each, kernel time 0.348 s (2.36 us each)
  round 3: 147456 mmaps, 0 failed: total 0.396 s, 2.68 us each, kernel time 0.357 s (2.42 us each)
  [after round 3] MemAvailable 17944 MiB, MemFree 11565 MiB, vram_used 11654 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 304 KiB, VmSize 9857 MiB, maps lines 147689
  first touch of one word per 64 KiB piece: 0.899 s, 6.10 us each, kernel 0.861 s
  [after touching one word per piece] MemAvailable 17928 MiB, MemFree 11546 MiB, vram_used 11654 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 18772 KiB, VmSize 9857 MiB, maps lines 147689
  then one 8-byte write to every 4 KiB page of every piece (9216 MiB spanned): 0.642 s, kernel 0.001 s
  [after touching every 4 KiB] MemAvailable 17913 MiB, MemFree 11530 MiB, vram_used 11654 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 18772 KiB, VmSize 9857 MiB, maps lines 147689

c) with all 147456 pieces mapped and touched
  a submission copying 64 KiB out of the pool buffer (us each, 3 runs of 2000): 43.7 44.5 44.2 
  one more mmap (extra slot, random piece):  mean 3.56 p50 3.21 p99 7.75 max 29.8 us (n=1000)
  one more mmap (extra slot, random piece):  mean 3.17 p50 2.88 p99 6.25 max 9.1 us (n=1000)
  one more mmap (extra slot, random piece):  mean 3.14 p50 2.82 p99 6.25 max 37.7 us (n=1000)
  10,000 random pieces, rep 1: munmap mean 3.81 p50 3.58 p99 7.01 max 60.7 us (n=10000); remap mmap mean 1.92 p50 1.87 p99 2.75 max 27.4 us (n=10000); first touch after remap mean 5.98 p50 5.58 p99 10.18 max 130.7 us (n=10000)
  10,000 random pieces, rep 2: munmap mean 3.58 p50 3.40 p99 6.20 max 40.0 us (n=10000); remap mmap mean 1.82 p50 1.72 p99 2.48 max 35.3 us (n=10000); first touch after remap mean 5.86 p50 5.57 p99 10.01 max 48.5 us (n=10000)
  10,000 random pieces, rep 3: munmap mean 3.52 p50 3.33 p99 6.10 max 37.9 us (n=10000); remap mmap mean 1.77 p50 1.67 p99 2.45 max 36.1 us (n=10000); first touch after remap mean 5.90 p50 5.58 p99 10.07 max 46.3 us (n=10000)
  burst of 4000 (rep 1): munmap 13.4 ms total (3.34 us each), remap 8.2 ms total (2.04 us each)
  burst of 4000 (rep 2): munmap 12.5 ms total (3.12 us each), remap 8.3 ms total (2.08 us each)
  burst of 4000 (rep 3): munmap 12.5 ms total (3.12 us each), remap 8.0 ms total (2.01 us each)
  mprotect, 10,000 pieces each way, alone, rep 1: to read-only mean 2.04 p50 2.19 p99 2.85 max 100.6 us (n=10000); back to rw mean 1.93 p50 2.12 p99 2.60 max 152.3 us (n=10000)
  mprotect, 10,000 pieces each way, alone, rep 2: to read-only mean 2.02 p50 2.18 p99 2.76 max 55.5 us (n=10000); back to rw mean 1.93 p50 2.12 p99 2.55 max 43.9 us (n=10000)
  mprotect, 10,000 pieces each way, alone, rep 3: to read-only mean 2.03 p50 2.17 p99 2.72 max 34.9 us (n=10000); back to rw mean 1.93 p50 2.12 p99 2.53 max 35.9 us (n=10000)
  mprotect, 10,000 pieces each way, with a thread doing munmap+mmap churn on the other half, rep 1: to read-only mean 5.60 p50 5.13 p99 10.61 max 682.0 us (n=10000); back to rw mean 4.90 p50 4.48 p99 9.75 max 256.7 us (n=10000); churn thread did 9942 munmap+mmap pairs in 0.11 s (94455 pairs/s)
  mprotect, 10,000 pieces each way, with a thread doing munmap+mmap churn on the other half, rep 2: to read-only mean 5.03 p50 4.55 p99 8.68 max 62.2 us (n=10000); back to rw mean 4.26 p50 4.13 p99 7.75 max 43.5 us (n=10000); churn thread did 9970 munmap+mmap pairs in 0.09 s (106951 pairs/s)
  mprotect, 10,000 pieces each way, with a thread doing munmap+mmap churn on the other half, rep 3: to read-only mean 4.96 p50 4.47 p99 8.20 max 43.2 us (n=10000); back to rw mean 3.95 p50 4.03 p99 7.20 max 39.7 us (n=10000); churn thread did 9976 munmap+mmap pairs in 0.09 s (111665 pairs/s)
  [end of tests] MemAvailable 17830 MiB, MemFree 11355 MiB, vram_used 11650 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 17288 KiB, VmSize 9865 MiB, maps lines 150690

e) free everything
  [after free] MemAvailable 17782 MiB, MemFree 11305 MiB, vram_used 2178 MiB | process: VmRSS 33 MiB, RssShmem 0 MiB, VmPTE 308 KiB, VmSize 393 MiB, maps lines 233
  [after free] heap 0 (system): size 16003 MiB, budget 15878 MiB, usage 0 MiB
  [after free] heap 1 (device-local): size 16368 MiB, budget 14189 MiB, usage 0 MiB
```
