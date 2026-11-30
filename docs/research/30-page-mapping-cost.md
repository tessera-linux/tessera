# 30. What `CopyPageMappingsBatchX` costs and how to cut it (2026-11-29)

Labels: **measured** (command named), **read** (file:line in this tree, or in a note named), **sourced** (URL or an
earlier note's own measurement, named), **guess**. Read-only investigation: no build, no game, no Wine, no GPU. The
only file written is this note. The logs are `runguarded2-tessera-005329`, `runstorethread1-tessera-002648` and
`runnolimit1-tessera-235805` in `<work>/poc/`. Each is one sample of a blind run, so workloads differ
(note 28, sections 9 to 16).

## 0. Result in eight lines

1. **read:** one call is, per 64 KiB page, up to three Wine calls (`UnmapViewOfFile2` of the old view, a placeholder split
   `VirtualFree`, `MapViewOfFile3` over the placeholder), all under one HLE mutex (`PHYSICAL`), one page after the other
   (`VICTORY_MAP_THREADS=1`). Commit is a no-op under Wine. Section 1.
2. **read:** the ledger scope covers the whole shim entry: record encoding, the `order` and `state` locks, the backend's
   submit and the HLE mapper. It includes any wait, but only waits on `Tracked` shim locks are named. The HLE's locks
   (`PHYSICAL`, `SHOWN`, `PAGES`) and Wine's are not. Section 2.
3. **measured:** the scope was on a thread other than the presenting thread in every period of the two logs that print the
   presenting-thread row (0.00 ms, 0.0 calls). Section 4.
4. **measured:** a call takes 60 to 85 ms on average (0.3 to 0.5 calls a frame, 26 to 40 ms a frame). That is longer than
   a 33 ms frame. The scope holds 30 to 47 % of wall time (mean of the ratio scope ms / frame ms, per period; one thread at
   that fraction fits, but the thread count is **not measured**).
5. **measured:** per period, scope ms per frame and frame time have Pearson r = 0.97 to 0.99 over all periods and 0.78 to
   0.94 with the slow outlier periods removed. The ratio is partly arithmetic (section 4). It is a correlation, not a cause.
6. **measured, from the log header:** all three logs ran the `target-remap` wineserver with `VICTORY_WINE_VIEW_INDEX=0`, the
   index OFF. The old codebase measured the per-remap cost growing 0.09 to 1.6 ms a call with the index off, and flat at 0.03 to
   0.06 ms with it on (sourced: `docs/knowledge/03-wine-and-driver-facts.md` section 1.3, from NOTES.md run V). Whether that holds
   in this build is **not measured**. It is the cheapest test in the list (section 5, item 1).
7. **guess:** the cost and the presenting thread's 455 us `VirtualQuery` (note 29) may share Wine's `virtual_mutex` in both
   directions. After the other agent removes the per-write query, measure this scope again before spending on it.
8. Whether the scope is on the frame's critical path is **not known** from existing logs. Section 6 proposes the smallest
   addition that answers it in one run.

## 1. The path, end to end

### 1.1 Shim entry (`crates/tessera-shim/src/queue.rs`)

- **read:** `copy_page_mappings` (`queue.rs:468`) opens `scope(Cat::PageMappings)` (`queue.rs:476`), checks the batch and
  range kinds, and flattens every batch into one `Vec<PageRangeEntry>`: one entry per title run, address advancing by
  `count << 16` (`queue.rs:490-512`). Kind 0 maps `count` pool pages from `start`, kind 1 maps pool page `start` once per page
  of the run, kind 2 unmaps, kind 3 leaves (`queue.rs:535-549`, `mappings()`).
- **read:** it records the call to the backend with `event()` (`queue.rs:515-523`). That goes through `Context::submit`
  (`backend.rs:504-535`): the `order` lock, then the `state` lock to swap the pending definitions, then
  `backend.submit_serial` (the null backend walks the opcodes and takes its own capture mutex, `backend.rs:228-253`), then
  `state` again. The locks are released before the next step.
- **read:** only after that does `map_pages` (`queue.rs:552`) call the host's mapper. `many_page_mapper()` is set, so one
  call of `map_aliases(&[(to, from, len)])` receives every mapping of the call. The hooks are installed by the HLE
  (`vendor/victory-hle/src/modules/d3d12x.rs:21-22`, through `hooks.rs:38-43`). Nothing else on this path calls Windows.
- **read:** with a backend that completes later (the live native path) the shim still applies the mapping in the same
  thread, at call time, not at queue completion (`queue.rs:524-531`). The title's call order is the order of application.

### 1.2 HLE mapper (`vendor/victory-hle/src/modules/xmem.rs`)

The launcher sets `VICTORY_MAP_THREADS=1` (`tools/run-tessera-boot.sh:43`, `run-tessera-live.sh:43`; the run `.env` files
of the three logs say the same, **measured**: `cat <log>.env`). So `side_by_side()` is 1 (`xmem.rs:1415-1424`) and:

- **read:** `map_aliases` (`xmem.rs:1317`) takes the early branch (`xmem.rs:1321-1323`):
  `ranges.iter().all(map_alias)`. This is one call of `map_alias` per `(to, from, len)`. `all` stops at the first range that
  returns false, so one failed range skips the ranges after it. Whether that happens is not visible in the logs: the shim
  logs `a page mapping failed` once, and the count of that line in `runnolimit1` is 0 (**measured**:
  `grep -c "page mapping" <log>`).
- **read:** `map_alias` (`xmem.rs:1293`) takes `PHYSICAL` (`xmem.rs:1297`) and holds it for the whole range. Then:
  `unmap(to, len)` (`xmem.rs:1848`), then for each 64 KiB page of the range `slice_at(from + k)` (a `BTreeMap` lookup) and
  `map(to + k, PAGE, slice)` (`xmem.rs:1713`). A range with `from` 0 only unmaps.
- **read:** `unmap` finds every view that overlaps the range and, for each, removes it from `PHYSICAL.views` and from `SHOWN`
  (a write lock per view, `xmem.rs:1872`), calls `UnmapViewOfFile2(..., MEM_PRESERVE_PLACEHOLDER)` once (`xmem.rs:1877-1885`),
  records the hole, and, for a view that reaches outside the range, maps the outside parts again (`xmem.rs:1894-1901`). The
  code's comment says the page mappings of the GPU make one view per page, so a range of N pages unmaps up to N views.
- **read:** `map` then `show` (`xmem.rs:1745`). `show` calls `MapViewOfFile3(MEM_REPLACE_PLACEHOLDER)` for the page when the
  placeholder at that address is exactly the page (`own`, from the hole the unmap just left; `xmem.rs:1714`). Otherwise it
  first calls `VirtualFree(MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER)` to split a page out (`split`, `xmem.rs:1732`) and then maps.
  `commit_shown` returns at once under Wine, because `commit` is `true` there (`xmem.rs:1787-1789`; section comment at
  `xmem.rs:640-660`: committed sections under Wine). `SHOWN` takes a write lock again to note the new view (`xmem.rs:1721`),
  and the `title_memory_*` notices are counters and no-ops (`vendor/victory-gpu-facade/src/memory_notices.rs:65-103`, **read**).
- **Counts, read:** per page of a range, at most one `UnmapViewOfFile2` (if a view of that page existed), at most one
  `VirtualFree` split, exactly one `MapViewOfFile3`: 1 to 3 Wine calls a page, plus two `SHOWN` write locks and the `BTreeMap`
  and `HashMap` updates. Per call of the title, the number of pages is **not in any existing log**.
  `VirtualProtect`, `VirtualAlloc2` and `VirtualQuery` are not called by this path.
- **read:** `map_alias` ignores whether the destination already shows the requested page. It always unmaps and maps.
- **read:** the other users of `PHYSICAL`: `XMemMapPhysicalPages` (`xmem.rs:1189-1260`, lock at `:1207`), the scatter path
  (`:1337`, `:1367`). `SHOWN` is read by DirectStorage's `write_physical`/`shown_at` (`xmem.rs:821`, `:924`). `PAGES` is read by
  the same and by `XMemMapPhysicalPages`.

### 1.3 What the Wine calls do (all sourced from earlier notes, not re-measured here)

- Under Wine each `MapViewOfFile3` and `UnmapViewOfFile2` is a wineserver request. The stock server walked a linear view list
  in `is_valid_view_addr` and `find_mapped_view` (80.4 % of user CPU in the former at 32,768 views, **sourced**:
  `<work>/target-remap/research/RESULTS.md`, symbolised stock server). The index patch removes that walk.
- The client side takes the process-wide `virtual_mutex` (**sourced**: note 29, section 3, read of Wine 11.20 `virtual.c:160`
  and `:727`, `:759`, `:785`, with the caveat in note 29 that which calls those lines belong to was not read).
- The old codebase's own code comment states the reasons for the grouping and the thread settings in `xmem.rs:1397-1424` and
  `:1038-1056` (**read**): one title thread maps and then submits; each mapping call waits for the process's address-space
  lock; 200 to 400 us a page in the world against 10 us in a menu; 16 threads mapped no more pages than one in the dorm (260
  ms a frame against 125).

## 2. What the ledger scope includes, and the locks

- **read:** `scope()` (`ledger.rs:355`) reads the clock when it is created and adds the elapsed time when it drops, to the
  category, only if it is the outermost scope on the thread (`ledger.rs:355-396`). `copy_page_mappings` creates it as its
  first statement and drops it on return, so the scope is the whole call: argument checks, `Vec` building, `event()`,
  `map_pages`. It includes every wait, whether on a lock, a wineserver reply or the scheduler.
- **read:** only `Tracked` locks record a wait, and only when `try_lock` fails (`ledger.rs:424-445`). The wait goes to the
  lock's counters and to the scope the thread is in (the "lock wait" field of the line). The tracked locks are `definitions`
  (`state`) and `submission order`. For this scope the ledger line says "lock wait 0.0" in the last line of `runnolimit1` and
  `runstorethread1` (**measured**: `grep "frame ledger: presents=" <log> | tail -1`). The `definitions` wait the line prints
  elsewhere (5 to 9 ms a frame) is another category (`descriptor views`, `Execute`).
- **Locks the path takes, with who else takes them (read):**

| Lock | Kind | Held by the page-mapping path | Others that take it | Counted in the ledger |
|---|---|---|---|---|
| `Context.order` | `Tracked<()>` | during `event()` only, a short submit | the presenting thread (Execute, Signal, Present, Wait) | yes (`submission order`; 0.00 ms in `storethread1`, 0.01 in `nolimit1`) |
| `Context.state` | `Tracked<Definitions>` | twice during `event()` | every definition (views, resources, pipelines) on any thread | yes (`definitions`) |
| `NullBackend.capture` | `Mutex` | during `event()` | every submit with the null backend | no |
| `PHYSICAL` | `Mutex<Physical>` (`xmem.rs:607`) | the whole `map_alias` of one range, across the Wine calls | `XMemMapPhysicalPages` and the scatter call (title threads, **thread unknown**), the pool of mapping threads if `MAP_THREADS` is above 1 | no (only the `span` of `XMemMapPhysicalPages`, which includes its wait) |
| `SHOWN` | `RwLock<Shown>` (`xmem.rs:549`) | write lock per view note or forget | DirectStorage `write_physical` and `shown_at` (read lock, on its worker threads) | no |
| `PAGES` | `RwLock<Pages>` (`xmem.rs:618`) | not taken by `map_alias`; read by `XMemMapPhysicalPages` | allocate, free, DirectStorage lookups | no |
| `BUSY.0` | `Mutex` (`xmem.rs:1445`) | at the end of each mapping call, a moment | the same mappers | no |
| Wine `virtual_mutex` and the wineserver | process-wide | every `MapViewOfFile3`, `UnmapViewOfFile2`, `VirtualFree` | every `VirtualQuery`, `VirtualProtect`, `WriteProcessMemory`, allocation, on every thread, **including the presenting thread** (note 29) | no |

- **read:** the presenting thread takes `order` and `state` (every Execute, Signal, Present, view definition) but the
  page-mapping path does not hold either while the HLE maps (`backend.rs:509-535`; `event()` returns before `map_pages`).
  So no shim lock lets this scope delay the presenting thread by more than the short submit.
- **read:** the presenting thread takes `PHYSICAL` only if the title calls `XMemMapPhysicalPages` or its scatter form on that
  thread. **That is not known.** The ledger's presenting-thread row prints scopes only; spans are summed without names
  (`ledger.rs:716-722`, `spans_on_presenting_thread`). The existing figure is 4.1 to 62 ms a frame of "spans and waits" on that
  thread, which also holds the title's kernel32 waits.
- **read:** the shared Wine lock is the one place where the presenting thread and this path meet for certain. The presenting
  thread calls `VirtualQuery` 88 times a frame (guarded store), which note 29 shows takes `virtual_mutex` and scans in it.

## 3. What the title uses these calls for

- **read (old layer's own comments, vendored):** "the title maps pages into a pool view, then has the GPU map them into its
  tiled heap" (`xmem.rs:1288-1293`); "all of the title's streaming goes through one thread, which maps the pages of a batch
  and then submits it" (`xmem.rs:1050-1056`); a page "took up to four calls ... twice: the title maps a page into its pool
  and then has the GPU map it into its tiled heap" (same comment). `docs/research/17-shim-boot.md:42` quotes the old queue code:
  the title streams textures with this call.
- **sourced (`docs/knowledge/04-the-title.md` section 4.2, run 22 probe):** 61,293 physical-page views, 10.25 GB, in sections of
  6,236, 710 and 185 MB; 1 to 10 mapping calls a frame in a usual frame, about 54 maps and 58 unmaps in the checkpoint scene,
  hundreds to thousands in cutscenes and streaming transitions (780 to 1,030 in a long frame, 4,736 in the worst).
- **sourced (`docs/research/24-loading-assert-3.md` section 1):** a window of the title's address space is filled with
  page-mapping calls from one registered pool; the pool pages of one reservation are not consecutive (shuffled).
- **Already tried in the old codebase (`docs/knowledge/02-ruled-out.md`):** E5, 16 mapping threads: "no more pages mapped,
  longer frames", reported by another author and not measured here. E6, stock Wine: the cost per remap grew 0.09 to 1.6 ms
  over a run; the indexed wineserver removed it (run V). The same file lists no test of skipping unchanged mappings, of
  coalescing runs, or of deferring the calls.
- **Not read anywhere:** whether the title waits on its own streaming thread inside a frame, that is, whether this call
  is on the critical path. The old notes call the title's fault cost "off the critical path because the title is not the
  pacer" (`docs/knowledge/01-where-the-frame-goes.md`); that is about faults, not mapping.

## 4. Per-period numbers

Method (**measured**): `FROM_S=130 sh tools/run-summary.sh <log>` for the averages, and a script of this session (in the
scratchpad, not in the tree) that parses each `frame ledger:` line with shim clock at or after 130 s: `frame X ms avg`,
`CopyPageMappingsBatchX Y ms (N calls`. One period is 60 presents. Each row is a period mean. A "ms per call" is `Y / N` for
the period (calls are printed to 0.1 a frame, so a period with 0.3 calls has a rounding spread of about 17 %).

| Log | Periods | Frame ms (mean) | Scope ms/frame: mean, sd, min to max | Calls/frame (mean) | ms per call (total ms / total calls) | Scope / frame (mean, min to max) |
|---|---:|---:|---|---:|---:|---|
| `guarded2` (16.4 presents/s, 1,389 draws, 1,745 dispatches) | 14 | 61.1 | 30.1, 19.4, 15.1 to 87.1 | 0.35 | 85.9 | 0.46, 0.30 to 0.76 |
| `storethread1` (11.8 presents/s, 668 to 685 draws) | 10 | 84.6 | 39.8, 23.4, 27.2 to 109.3 | 0.52 | 76.6 | 0.45, 0.38 to 0.67 |
| `nolimit1` (15.6 presents/s) | 41 | 65.1 | 27.9, 12.3, 17.6 to 80.9 | 0.46 | 61.1 | 0.42, 0.32 to 0.64 |

Per-period ms per call spread over 29 to 211 ms (`nolimit1`: single periods at 29.0 and at 211.3; `guarded2`: 40.7 to 188.0).
The calls column is too coarse for a finer statement.

Correlation across periods (Pearson r, **measured**, same script):

| Log | r (frame ms, scope ms/frame), all periods | same, periods with frame at or under 80 ms | n |
|---|---:|---:|---|
| `guarded2` | 0.98 | 0.94 | 14, 12 |
| `storethread1` | 0.99 | 0.78 | 10, 7 |
| `nolimit1` | 0.97 | 0.78 | 41, 36 |

Reading it: both columns are period totals divided by 60. If one thread is inside the scope for a fraction f of the wall
time, scope ms per frame is f times frame ms, so a high r follows even if the scope delays no one. The informative facts are
(a) f stays between 0.30 and 0.47 in ordinary periods and rises to 0.60 to 0.76 in the periods with a 1 to 3 s frame (the
`max` field of the ledger line reads 1,098 to 2,896 ms in these), and (b) the slow periods have both more mapping time and
longer frames. That is **association only**. The mapping thread might be slow because the machine is stalled, or the frame
might be slow because the mapping thread is.

**Presenting-thread row, measured:** `guarded2` and `storethread1` print `present_thread:CopyPageMappingsBatchX=0.00` and
`#=0.00` in every period (last line: `grep "frame ledger: presents=" <log> | tail -1`; summary rows "CopyPageMappingsBatchX 0.00 0.0").
`nolimit1` predates that row. So in the two logs the call never ran on the presenting thread.

**One cross-measure, `guarded2` (14 periods, measured):** the presenting thread's `VirtualQuery` averages 298 to 593 us per
call (455 mean). Pearson r between that figure and the scope's share of wall time is 0.57, and between it and scope ms per frame
is 0.48 (n = 14). The two move together in either direction of cause, and note 29 shows both calls share `virtual_mutex`.

**Not available in any log:** pages per call, the Wine call counts and their times, which thread ran the call, how many
threads ran it at once, and the lock waits on `PHYSICAL`.

## 5. Ways to cut the cost, ranked

Ranking is by expected size of the cut for the effort, with the weakest evidence last. "Useless if" is the measurement
that would show the idea gives nothing. Every run named needs the user's `go` and the standing rules in `docs/STATE.md`.

| # | Idea | Size | Risk | Useless if | Fits the shared-title-memory plan |
|---|---|---|---|---|---|
| 1 | Run with the indexed wineserver: `VICTORY_WINE_VIEW_INDEX=1` in the launcher environment (the wrapper `target-remap/bin/wine` passes it through; the logs print the value) | S, a launcher line, no code | Low. The patch is the old run V's, 15 minutes, no assert hit (sourced). Under this build, untested; the patch's stated risk is `assert(!duplicate)` in `add_mapped_view` | Same-workload scope ms per call is unchanged within the 61 to 86 ms band above, or wineserver CPU was never the cost | The Wine calls are dropped by the plan, so this is thrown away later. It is the one idea that needs no code and tests whether Wine's per-view cost is the cost |
| 2 | Wait for the per-write `VirtualQuery` removal, then re-measure this scope (section 0, item 7) | S, no work | None | The scope's ms per call is unchanged after the change on a matched workload | Independent of the plan |
| 3 | Skip the unmap and map when the destination page already shows the requested slice. In `map_alias` compare `slice_at(to + k)` with the slice at `from + k` (same section pointer and index) and drop the pair; coalesce kind 3 ("leave") the same way | S to M | Low to medium: hole and `SHOWN` bookkeeping must stay exact; the title may rely on a fresh view only through our own state, which this build no longer guards | A counter (pages already equal / pages asked) reads near 0. **Unmeasured**: the old code's comment says the page was mapped into a pool, then into a heap, which are different destinations, so equal pairs may be rare | The comparison transfers: the pool plan needs the same "what does this address show now" table (plan step 3, "prevalidation" and "an alias that refers to a destination changed earlier in its batch") |
| 4 | Map runs, not pages: where the source slices are consecutive in one section, one `MapViewOfFile3` over the run (as `XMemMapPhysicalPages` does at `xmem.rs:1228-1242`) | M | Medium: a later per-page unmap then splits the long view and maps the outer parts again (`xmem.rs:1894-1901`), moving cost to the next call | A counter of runs against pages in `map_alias` reads runs near pages. Note 24 shows the pool pages of one reservation are shuffled, so the expected run length is short (sourced, not counted) | The plan's step 3 starts with 64 KiB pages and lists "adjacent-run merging" for binding; the idea survives there, the Wine call does not |
| 5 | Avoid unmapping on kind 2 until the address is remapped (lazy unmap) | S | Medium: views keep sections alive longer; a title read of an "unmapped" address would no longer fault; the real renderer later reads the same view table | Few kind-2 pages are remapped before the next frame (counter) | Thrown away by the plan (pieces over owned extents have their own unmap) |
| 6 | Defer the whole call off the title's thread (queue it to a worker, return at once) | M | High: the title may touch the mapped addresses right after the call; the queue's own order is the contract | The scope is not on the critical path (section 6 shows that first): then nothing is gained by deferring | The plan's "consume map changes once at the owner and pass ordered visibility" is a deferral with order; a one-off worker here would be redone |
| 7 | More mapping threads (`MAP_THREADS=8`) | S | High: old code comment and ruled-out E5 record no gain and longer frames; groups hold `PHYSICAL` | Scope ms per call unchanged or worse on a matched workload. The old evidence says to expect this | Thrown away by the plan |
| 8 | Do the mapping without Wine bookkeeping: Linux `mmap(MAP_FIXED)` pieces over owned extents from a unix library, 2.5 to 2.6 us a mapping (sourced, `docs/knowledge/03-wine-and-driver-facts.md` 1.3, section 4) against 30 to 1,600 us a remap in Wine | L | Medium to high: Wine's view list no longer matches the address space (`VirtualQuery` answers, `VirtualFree` of an extent, `vm.max_map_count`); plan step 2 lists the tests | The measured 2.5 us stays above the Wine call's cost when the index is on (0.03 to 0.06 ms): then the gain is under 20x and the work is not what limits the frame | This is the plan (steps 2 and 3). Items 1, 5, 6, 7 are dropped when it lands; 3 and 4 become table logic |

Notes on the ranking (guess, not measured): items 1 and 2 are first because they cost nothing in code and each tests a
cause. Item 8 is the largest cut and is the plan's own work, so it is not a separate project. Items 3 and 4 cost code in a
path the plan replaces, so write them only if counters (section 6) show a large share of equal pairs or long runs.

## 6. Smallest extra instrumentation for one three-minute run (described, not implemented)

Goal: show in one run (a) whether this scope delays the presenting thread and (b) the per-call counts the ledger lacks.
The ledger already keeps per-thread spans (`ledger.rs:668-722`), and the HLE already records `timeline::span` names. Four
additions, smallest first:

1. **No code: `VICTORY_DSTORAGE_LOG=<file outside the tree>`** (read: `dstorage.rs:705-735`, `xmem.rs:969-1017`). While it is
   set, the HLE counts, each second, in `map_costs()`: calls of the title's map call, pages, ms, longest call, ms waited for
   `PHYSICAL`; calls and ms of the alias copies (`map_alias`); and the count and ms of each `UnmapViewOfFile2`, split,
   `MapViewOfFile3` and commit. That gives pages per call and Wine calls per page from the same run. It also logs every
   DirectStorage request and file open (extra I/O). The file may hold title data, so it stays outside the tree and out of
   notes. Run it as a separate run from the ones whose rate is compared, to keep the rate clean.
2. **Per-name spans of the presenting thread in the ledger line.** Print `present_thread:span:<name>` for each span that the
   presenting thread entered (today only the sum is printed, `ledger.rs:716-722`). This answers whether the presenting thread
   calls `XMemMapPhysicalPages` (and so takes `PHYSICAL`), and how much of its 4 to 62 ms of "spans and waits" is the title's
   kernel32 waits.
3. **Wait time on the locks this path holds.** In `xmem.rs`, `physical()` and the write side of `SHOWN` do `try_lock`, and on
   failure time the wait and record it as a `timeline::span("xmem PHYSICAL wait")` and `("xmem SHOWN wait")`. A free lock costs
   one `try_lock`, as in `Tracked`. Item 2 then shows the part of those waits that fell on the presenting thread. The scope
   itself could also print, in the ledger line, the wait for `PHYSICAL` split by whether the waiter was the presenting thread.
4. **A "mapping in flight" flag read by the presenting thread.** A global counter incremented and decremented around the Wine
   calls in `counted()` (`xmem.rs:996`) and around `map_alias`. In the guarded store's query scope (`StoreQuery`) the
   presenting thread reads it before and after the `VirtualQuery`, and adds the elapsed time to one of two buckets: "a
   mapping call was in flight at either end" and "none". The ledger prints both buckets with their call counts. In one run this
   shows whether queries are slower while a mapping call is in flight, from the same thread and the same window, which is the
   control note 29 lacks. If the other agent removes the query first, the same flag can wrap the presenting thread's `Execute`
   scope instead, and the bucket total then reads how much of its time overlaps a mapping call.

What would prove the instrumentation wrong: if buckets hold similar per-call means, if `PHYSICAL` waits on the presenting
thread read about 0 and the presenting thread has no `XMemMapPhysicalPages` span, then this scope does not delay it through
a lock we can name, and the remaining overlap is Wine's own lock (item 4's flag with an equal mean says that too).

## 7. Unmeasured

- Pages per call and Wine calls per page (item 1 of section 6 answers it).
- Which thread runs the call, and how many at once. Whether the title's streaming thread is on the frame's critical path.
- Whether `PHYSICAL` is contended and by whom.
- Whether the index-on server lowers the per-call time in this build.
- The share of mapping time that is the HLE's own work (hash and tree updates, allocations) against the Wine calls.
- One sample per log, blind runs, workloads that differ between logs: the table is a description of three runs, not a
  rate for the title.
