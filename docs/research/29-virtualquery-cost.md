# 29. What a `VirtualQuery` costs under Wine, and why (2026-11-29)

Labels: **measured** (command named), **read** (file:line of Wine source read), **guess**.

## 0. Question and answer

Section 16 of note 28 measured about 455 us per `VirtualQuery` (40.35 ms for 88.8 calls a frame) on the
presenting thread in the title. Two guesses: (a) a Wine lock held by threads that change mappings;
(b) a scan of per-page protection to the end of the region, which is slow in a multi-gigabyte uniform region.

- **measured:** idle, with no other thread, the call costs 0.8 us on a small region and grows linearly with the
  number of pages between the queried address and the end of the uniform region: 14.9 us (1 GiB), 57.6 us
  (4 GiB), 146.9 us (10 GiB), all at the start of the region. Half-way costs half. The last page costs 0.8 us.
  That is guess (b), directly.
- **measured:** other threads mapping/unmapping sections add a tail (p95 about 30 us) but leave p50 at 0.8 to 1.0 us.
  Other threads calling `VirtualProtect` in a loop raise p50 of a small query to 6 to 12 us and p95 to 120 to 990 us
  (max 13 ms). That is guess (a), in a weaker form: contention exists, and only protection churn makes it large.
- **no condition reproduced a p50 near 455 us.** The largest p50 was 147.9 us (10 GiB, start). Under three
  protection-churn threads, p95 of small queries reached 500 to 990 us, so a mean of 459 us is reachable by
  contention tails alone, but the benchmark did not measure means. Which one is the title's cause is **not settled**.
- **guess (extrapolation, not measured):** linear extrapolation of 14.7 us per GiB gives 455 us at about 31 GiB
  of uniform region between the address and the region end.

## 1. Benchmark

`crates/tessera-shim/tests/wine/store_bench.c` gained a mode: `store_bench.exe query` (the default run is unchanged).
Each cell is 4,000 timed calls (`QueryPerformanceCounter` around each `VirtualQuery`), addresses 4 KiB aligned at
base+4 KiB ("start"), the middle, and the last page ("end"). Pages are never touched. Memory in use stayed small
(Wine's per-page protection bytes only). Load threads: map/unmap of a 64 KiB section (`map`), or
`VirtualProtect` toggling RW/RO on four pages of an unrelated allocation (`prot`), one or three threads.

```sh
sh crates/tessera-shim/tests/wine/build_store_bench.sh
bench_prefix=$(mktemp -d /tmp/tessera-store-wine.XXXXXX)
WINEPREFIX="$bench_prefix" DISPLAY= WAYLAND_DISPLAY= WINEDEBUG=-all \
  WINEDLLOVERRIDES=winemenubuilder.exe=d timeout 300s \
  "<work>/target-remap/bin/wine" \
  "$PWD/target/wine-store-bench/store_bench.exe" query
```

One run, one sample per cell; the whole run took under the 300 s timeout. 10 GiB `MEM_RESERVE|MEM_COMMIT`
`PAGE_READWRITE` and 4 and 10 GiB pagefile-backed sections all succeeded (overcommit mode 0 on this machine,
nothing touched).

## 2. Results, p50 / p95 in us (measured)

Region column is what `VirtualQuery` returned as `RegionSize`.

| Target | Where | Region | idle | map x1 | map x3 | prot x1 | prot x3 |
|---|---|---:|---:|---:|---:|---:|---:|
| private 64 KiB | start | 60 KiB | 0.8 / 0.9 | 1.0 / 31.0 | 1.0 / 33.1 | 6.9 / 143.9 | 8.1 / 615 |
| private 64 KiB | end | 4 KiB | 0.8 / 1.0 | 0.8 / 29.8 | 1.0 / 34.2 | 6.3 / 184.0 | 8.4 / 499 |
| private 1 GiB | start | 1 GiB | 14.9 / 18.7 | 15.6 / 24.5 | 16.0 / 20.0 | 15.6 / 18.7 | 15.6 / 16.3 |
| private 1 GiB | middle | 512 MiB | 7.9 / 7.9 | 8.5 / 16.7 | 8.4 / 8.6 | 8.4 / 8.5 | 8.5 / 11.0 |
| private 1 GiB | end | 4 KiB | 0.8 / 0.8 | 1.0 / 29.6 | 0.9 / 32.9 | 12.9 / 130.9 | 8.1 / 601 |
| private 4 GiB | start | 4 GiB | 57.6 / 61.2 | 58.4 / 67.2 | 61.2 / 67.4 | 60.2 / 64.0 | 60.1 / 66.6 |
| private 4 GiB | middle | 2 GiB | 29.2 / 33.6 | 31.6 / 34.7 | 30.5 / 35.4 | 29.9 / 34.3 | 30.0 / 37.3 |
| private 4 GiB | end | 4 KiB | 0.8 / 0.8 | 0.8 / 26.8 | 1.1 / 34.6 | 6.7 / 144.8 | 7.9 / 892 |
| private 10 GiB | start | 10 GiB | 146.9 / 223.4 | 146.8 / 175.1 | 147.7 / 170.8 | 143.3 / 166.6 | 147.7 / 169.6 |
| private 10 GiB | middle | 5 GiB | 74.0 / 111.4 | 77.2 / 141.9 | 77.2 / 90.3 | 72.6 / 76.3 | 72.7 / 81.0 |
| private 10 GiB | end | 4 KiB | 0.8 / 0.8 | 1.0 / 30.0 | 1.1 / 37.7 | 6.5 / 159.7 | 8.3 / 875.8 |
| 4 GiB reserve, then commit | start | 4 GiB | 59.5 / 64.3 | 58.5 / 68.6 | 61.3 / 85.2 | 60.2 / 66.2 | 58.5 / 81.3 |
| fragmented 256 MiB, 4096 x 64 KiB RW/RO | start | 60 KiB | 0.8 / 1.1 | 0.8 / 29.4 | 1.0 / 39.7 | 6.6 / 159.3 | 8.1 / 929.7 |
| fragmented | middle | 60 KiB | 0.8 / 0.9 | 0.9 / 28.7 | 1.0 / 33.8 | 12.7 / 148.6 | 8.1 / 860.3 |
| fragmented | end | 4 KiB | 0.8 / 0.8 | 0.8 / 29.8 | 0.9 / 32.1 | 6.5 / 170.2 | 8.5 / 861.1 |
| section view 64 KiB | start | 60 KiB | 0.8 / 0.9 | 0.8 / 29.5 | 0.9 / 31.5 | 7.4 / 143.4 | 8.3 / 967.6 |
| section view 4 GiB | start | 4 GiB | 57.6 / 61.8 | 58.4 / 73.7 | 58.4 / 62.5 | 58.4 / 62.1 | 58.8 / 64.2 |
| section view 4 GiB | middle | 2 GiB | 29.2 / 33.5 | 29.9 / 37.7 | 30.0 / 30.4 | 29.9 / 32.9 | 30.0 / 30.1 |
| section view 4 GiB | end | 4 KiB | 0.8 / 0.8 | 1.0 / 30.4 | 0.9 / 32.9 | 6.8 / 161.6 | 8.2 / 991.4 |
| section view 10 GiB | start | 10 GiB | 147.4 / 171.3 | 146.7 / 173.0 | 147.8 / 161.0 | 147.9 / 179.1 | 147.8 / 156.9 |
| section view 10 GiB | middle | 5 GiB | 71.8 / 75.8 | 75.3 / 79.1 | 75.1 / 85.5 | 74.7 / 86.6 | 75.3 / 79.2 |
| section view 10 GiB | end | 4 KiB | 0.8 / 0.8 | 1.0 / 30.7 | 0.9 / 36.3 | 9.2 / 146.1 | 8.2 / 777.9 |

Not tabulated (same file): the middle and end rows of the 64 KiB cases, the 4 GiB two-step end rows, the 4 GiB
section 64 KiB middle row, and p99/max for every cell. Largest maxima: 13.0 ms (private 64 KiB start, prot x3),
8.3 ms (1 GiB end, prot x3). The raw output of the run is `q1.txt` in the agent scratchpad and is not kept in the tree.
Churn operations in the phases: 10,416 (map x1), 23,819 (map x3), 637,546 (prot x1), 1,998,802 (prot x3).

Observations on the table (measured):

- Scan cost does not depend on private or section-backed, nor on reserve+commit in one call or two.
- Scan cost is not reduced by other threads and is not raised by them in the scan-dominated cells (p50 flat to
  within 5%). Protection churn does not touch p50 of the big-region start/middle queries, but it does raise the
  tails of the cells that would otherwise be sub-microsecond.
- Fragmentation helps: the scan stops at the first protection change, so a fragmented map costs the same as a
  small region (0.8 us idle).
- Protection churn costs a 4 KiB `VirtualQuery` 6 to 12 us p50 even with a single other thread, but the map/unmap
  churn costs only a p95 tail of about 30 us with p50 unchanged.

## 3. What the Wine source says

The installed Wine is 11.20. The local tree `<home>/Code/src/wine` is `proton-wine-10.0-4` (`git describe`), not
11.20, and `<work>/target-remap` holds only a patched wineserver and a binary, no
client source. I therefore read upstream `wine-11.20` `dlls/ntdll/unix/virtual.c`
(`https://raw.githubusercontent.com/wine-mirror/wine/wine-11.20/dlls/ntdll/unix/virtual.c`, saved in the
scratchpad) and checked with `diff` that `get_vprot_range_size` and `get_committed_size` have bodies identical to
the Proton 10.0-4 copy (`dlls/ntdll/unix/virtual.c:1315-1358` and `:2664-2699` there). The `target-remap`
patch (`research/wine-11.20-view-index.patch`) changes only `server/` files by its diff header list
(first lines read); the client `NtQueryVirtualMemory` path in the benchmark is the stock client.

Read, all in 11.20 `dlls/ntdll/unix/virtual.c`:

- `:160` `static pthread_mutex_t virtual_mutex;` one mutex for the whole map. (Initialised recursive in the
  Proton copy at `:3836`; the 11.20 init line was not read.)
- `:5276-5330` `fill_basic_memory_info`: block signals and lock `virtual_mutex` (`:5287` `server_enter_uninterrupted_section`),
  find the view, then `info->RegionSize = get_committed_size( view, base, ~(size_t)0, &vprot, ~VPROT_WRITEWATCH )`
  at `:5321`, unlock. The scan runs inside the lock.
- `:2037-2070` `get_committed_size`: for a non-`SEC_RESERVE` view the size is `min( view->size - offset, max_size )`,
  then `get_vprot_range_size`. The max is the end of the view, so the scan limit is the end of the whole
  allocation, not of a page or a 64 KiB slot.
- `:852-895` `get_vprot_range_size`: compares one byte per 4 KiB page in the page-protection table, 8 bytes at a
  time (`:883` the word loop), returning at the first word that differs. Cost is linear in pages to the first change
  or the end. Pages are 4 KiB, so 10 GiB is 2,621,440 bytes, 327,680 word steps.
- `:5186` `NtProtectVirtualMemory` calls `get_committed_size( view, base, size, ... )` with the requested size as the
  limit, so its scan is bounded by the range being changed. Callers at `:5420` (`get_memory_region_info`) and
  `:5652` also use it.
- `fill_basic_memory_info` for `process != NtCurrentProcess()` goes through a server APC (`get_basic_memory_info`,
  Proton copy `:5855`); the title queries its own process, so the local path applies. (read in the Proton copy only.)

Reading the numbers against the code: 146.9 us over 327,680 word steps is 0.45 ns per step (measured / read-derived);
14.9, 57.6 and 146.9 us for 1, 4, 10 GiB are proportional to size within 3%. This is what a linear word scan
predicts. The code predicts the mutex cost in `fill_basic_memory_info` is the same mutex taken by every
mapping and protection call (`server_enter_uninterrupted_section( &virtual_mutex...` appears at `:727`, `:759`,
`:785` and elsewhere; which calls those lines belong to was not read), so (a) is possible by the code; the measured
effect is large only with protection churn.

## 4. Consequences

1. **Caching the query on our side.** (measured) The cost depends on the distance from the address to the end of
   the uniform region, so the same address always costs the same until the map changes. A cache keyed by
   allocation (base, size, protection), invalidated on our own remap/protect/free calls, removes the scan and the
   lock. (guess) The size of the saving in the title is unmeasured until we know the region size at the 46 recorded
   write addresses. A cheap test in the title: log `RegionSize` returned for each distinct write address once.
   If those regions are in the 10 GiB range or larger, (b) explains the 455 us; if they are 60 KiB, only contention
   can.
2. **Page-mapping calls.** (read) The scan is not in the mapping path: it is in `NtQueryVirtualMemory` and
   `NtProtectVirtualMemory`, and the latter's scan is bounded by the requested range. (read, partial) The lock is
   shared. (measured) A protection-change thread slows a small `VirtualQuery` by 8x at p50 and by 100x+ at p95,
   and map/unmap does not. Whether the title's `CopyPageMappingsBatchX` (26 to 40 ms a frame) suffers from
   the scan was not measured here. Whether it suffers from lock contention in the reverse direction (a query taking
   100 to 450 us under the lock delays everyone else) is a guess; the benchmark timed the queries only, not the
   churn threads' own latency.

## 5. Unmeasured

- Region sizes at the title's real write addresses, and the mix of protection and map calls in the title (the
  deciding data for 455 us).
- Mean per call (the benchmark reports p50, p95, p99, max; 40.35 ms / 88.8 is a mean).
- Latency of the churn threads' own calls while queries run.
- Whether a title view of 30 GiB or more of uniform memory exists (the extrapolation above).
- `VirtualProtect` no-op alternatives (not required, not added).
- Different Wine versions or a Proton build; one run, one machine.
