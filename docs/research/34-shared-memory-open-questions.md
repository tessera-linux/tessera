# 34. Shared title memory: the questions step A leaves open (2026-11-29)

Labels: **measured** (command named), **code** (file:line in this tree), **sourced** (URL or an earlier note's own
measurement, named), **guess** (reasoning, not observed). Read-only work: no build, no Wine, no game, no GPU, nothing
edited except this note. Counts and timings only: no addresses and no log text with title data. Line numbers of
`vendor/victory-hle` are those of the vendored source, which the other agents do not edit. The facade file
`vendor/victory-gpu-facade/src/pool_bridge.rs` was being written while this note was written; it is cited by function.

## 0. Answers in short

1. **DirectStorage page-list destinations bypass the view.** Every page-list write goes into the section's own kept
   whole-section view (`Section::window`, xmem.rs:408-446) or into a temporary view of the section (`View::map`,
   xmem.rs:736-759). Neither is the title-visible address, so an overlaid pool page misses the bytes. Raw destinations
   do write through the title address and are covered. "Wrong if (c)" of note 31 will fire by design, not by accident.
   Smallest facade-side remedy: section 1.4.
2. **Two other bypasses of the title address exist, both in the HLE (section 2).** The rest (page moves, aliases,
   zero-fills, the shim's stores, the renderer's reads) go by address or by (section, index) identity and are not
   broken by the overlay. One read path, `process_vm_readv` in the renderer, may refuse overlaid memory (section 2.3).
3. **Notices cover the physical pages and the title's `XMemVirtualAlloc` calls, and nothing else.** The title makes very
   few `XMemVirtualAlloc` calls (at most 3 per class in a 225 s run) because it sub-allocates from a handful of large
   reservations. The share of copy-stage bytes under overlaid physical-page views cannot be computed from any existing
   log: the stage log has no split by allocation class. Bounds from other data: 41 to 72 % of buffer bytes, 90 % of mapped
   slots (section 3). The note also finds that the "167 to 260 ms a frame" figure for the copy stage is a cumulative total
   (section 3.4).
4. **Double counting: yes, unless something releases the section's pages.** An overlay replaces the mapping, not the
   file's pages. Bound for the title with the pool on and no release: 7.59 GiB (tonight's resident figure) plus up to
   6.96 GiB of pool, 14.5 GiB. Pool pages may not show in the process's resident figure at all (section 4.4).
5. **`vm.max_map_count` is 1,048,576 here (measured).** The overlay adds one mapping per 64 KiB page shown, at most
   about 242,000 on the recorded checkpoint, 23 % of the limit. Adjacent merging is unmeasured for the pool's kind of
   mapping and does not help shuffled pages.
6. **Added time per frame: about 0.3 to 5 ms for the system calls alone** at 50 to 800 pages remapped per frame, rising
   to 30 ms in the worst frame seen. The two-way copies the correct remedy needs add 4 to 5 times as much again. The
   overlay saves nothing on the remap path: the HLE still does all of Wine's work.

## 1. DirectStorage page-list destinations (note 31, table row 6)

### 1.1 The request's destination, two forms

`into_destination` (dstorage.rs:1594-1647) splits on `PAGE_DESTINATION` (dstorage.rs:1601):

- **Raw address (no flag), dstorage.rs:1601-1617.** `fill` writes to `request.destination` itself through a slice made
  at that address (dstorage.rs:1609-1611). This is the title-visible address. An overlaid pool page receives the bytes.
  The kernel's own file reads into it work, as measured for a piece in the Wine test (knowledge/03 section 4, item 3:
  "ReadFile straight into a piece works and the GPU reads the bytes"). Afterwards it calls `kernel_will_write(at, len)`
  when `stream_notice()` is on (the default, xmem.rs:~600 `stream_notice`), else `title_memory_written(at, len, false)`
  (dstorage.rs:1612-1616).
- **Page list (flag set), dstorage.rs:1618-1646.** The destination is a list of the title's physical page numbers,
  not an address. `into_pages` (dstorage.rs:1650-1693) writes the pages, by one of three routes below, then reads the list
  again up to three times and writes any pages it now names (dstorage.rs:1626-1640).

### 1.2 Every write path of a page list, with file:line

| # | Route | Where the bytes go | Overlay |
|---|---|---|---|
| P1 | `page_window` for one run of consecutive slices of one section (dstorage.rs:1653-1657, xmem.rs:887-901) with `Section::window` available | `Window::Kept`: the section's kept view, made once by `MapViewOfFile(self.handle, FILE_MAP_WRITE, 0, 0, whole section)` (xmem.rs:418). The slice is built at xmem.rs:876. This is a second mapping of the section, at an address of its own | **misses** the bytes |
| P2 | `page_window` when `window()` returns `None` (`VICTORY_SECTION_WINDOW=0`, a failed map, or a commit that fails, xmem.rs:408-446) | `Window::Own(View::map(..))` (xmem.rs:894): `MapViewOfFile` of the slice range (xmem.rs:741-748) at an address of its own, unmapped when the write ends (xmem.rs:770-775) | **misses** |
| P3 | `write_physical` for pages that are not one run (dstorage.rs:1668-1678, xmem.rs:832-853): per run, `window()` then `copy_nonoverlapping` (xmem.rs:839-842), else `View::map` (xmem.rs:844-847) | The same two mappings as P1 and P2 | **misses** |

The bytes land in the file that backs the section. `commit` is a no-op under Wine (xmem.rs:1787-1789, and the
`SEC_COMMIT` creation at xmem.rs:653-662), so no call to the host marks them.

Section views and the Wine views of the title are two mappings of one file. Before the overlay a write through P1 to P3
was visible at every title view of the page at once. After the overlay the title views of an overlaid page show the pool
page, and the file's page is a separate copy.

### 1.3 What the HLE tells the facade, and when

`pages_written` (xmem.rs:951-962) runs after P1 to P3 succeed (dstorage.rs:1655 and :1676). It calls `shown_at`
(xmem.rs:910-948), which returns the title addresses that show the written bytes, byte for byte, and then, per run:

- `kernel_will_write(at, bytes)` when `VICTORY_STREAM_NOTICE` is not `0` (the default), or
- `title_memory_written(at, bytes, true)` when it is `0`.

Facts that follow from the code:

- **The notice arrives after the bytes are in the section**, with the address of each title view that shows them. The
  notice's name says "will write"; it is called when the data is there (xmem.rs:944-948 comment).
- **No notice exists for pages that no view shows.** `shown_at` returns an empty list for them (xmem.rs:2631 test,
  "mapped nowhere"), so the loop at xmem.rs:956 does nothing. The HLE's own comment says writes to unmapped pages are
  normal: `write_physical` copies "whether or not they are mapped anywhere" (xmem.rs:826-828), and `map` is the place
  that catches up on bytes "DirectStorage put in earlier, without notice at these addresses" (xmem.rs:1719-1721).
- **With the default `VICTORY_STREAM_NOTICE`, the raw path and the page path both reach `kernel_will_write`.** The bridge's
  `kernel_write` counter (pool_bridge.rs `kernel_write`, `n_kernel_write`) therefore counts raw writes, which the overlay
  handles, together with page writes, which it does not. With `VICTORY_STREAM_NOTICE=0` the page path calls
  `title_memory_written(.., true)` and the raw path calls `title_memory_written(.., false)` (dstorage.rs:1615), which the
  facade can tell apart (`memory_notices.rs` `title_memory_written` takes `pages`). A launcher environment line is enough;
  no HLE edit.
- **The bridge seeds each page of a section once.** `views` reads the Wine view the first time a (section, page) is overlaid
  and sets a seeded bit (pool_bridge.rs `views`, `set_seeded`). Later overlays of the same page copy nothing. This is
  right only if no writer other than the title's own stores touches the section's file after the first overlay.
  P1 to P3 are such writers.

### 1.4 Smallest facade-side remedies (HLE stays byte-identical)

Three cases, each with its own remedy:

- **A. Written while shown (a notice arrives).** Needs the section's bytes after the overlay. The facade can make its own
  read view of the section: it is given the section handle by `title_memory_section(section, bytes, ..)` (xmem.rs:680) and
  the HLE's own code shows that `MapViewOfFile(handle, ..)` of a whole section works (xmem.rs:418). On
  `title_memory_written(at, len, true)` (set `VICTORY_STREAM_NOTICE=0`) the facade copies `len` bytes from the section
  view, at the offset its `views` table gives for `at`, to the title address `at`. The notice is byte-exact, so only the
  written bytes are copied. Cost: one copy of the written bytes. Memory: the facade view maps the same file pages, so it
  adds no RAM, only one mapping per section.
- **B. Written while unshown, after the page was seeded.** No notice. The seeded bit makes the bridge keep a pool page
  that is older than the section. Remedy: keep the invariant "while no title view shows the page, the section's file is
  the truth; while one does, the pool page is". Two copies: section to pool when the first view of a page appears (clear
  the seeded bit when the last view goes), and pool to section when the last view of a page goes, before the system call
  (the unmapping notice comes before the call, xmem.rs:1877, so the overlay is still readable then). The bridge already
  batches a mapping change with `title_memory_remapping` (`begin_change`, `end_change`); pages re-shown inside the same
  change (the partial-unmap path re-maps the parts that stay, xmem.rs:1894-1901, and `title_memory_splitting` announces it,
  xmem.rs:1875) must not be copied back. A page shown at several addresses (up to 9 in the recorded checkpoint, note 07)
  needs a show count.
- **C. Alternative to B: detect instead of repair, for the first run.** At the last unshow, store a checksum of the section
  view's page; at the next overlay of that page compute it again. A difference counts a section write made while
  unshown (the hole in case B) without moving data. Cost: one hash of 64 KiB per unshow and per overlay.

What would prove B wrong as a design: the counter of C reads 0 over a boot that streams (the HLE's loads write mapped
pages only), in which case A alone is enough and B's two copies per remap are wasted.

No remedy of this kind needs an edit of `xmem.rs`. The structural fix (create the section from our own memfd so that
the section's file and the pool are the same pages, knowledge/03 section 4.1) would change `CreateFileMappingW` at
xmem.rs:653 and is outside this note's rule.

## 2. Other writers and readers of section memory that bypass the title address

All rows are code reading except where marked.

### 2.1 The HLE

| What | Where | Goes by | Overlay |
|---|---|---|---|
| Kept whole-section view, written by DirectStorage | xmem.rs:408-446 (`window`), :476-496 (`Drop` unmaps it), P1 and P3 above | its own address | **breaks** (section 1) |
| Temporary slice views | xmem.rs:736-775 (`View::map`, drop), P2 and P3 | its own address | **breaks** |
| `commit_shown`, `commit` of the pages a view shows | xmem.rs:449-470, :1787-1800 | Wine: returns at once (`on_wine()`); Windows: `VirtualAlloc(MEM_COMMIT)` on the view | none under Wine |
| `XMemMapPhysicalPages`, scatter, `change` | xmem.rs:1189-1247, :1250-1290, :1535-1612 | `map` and `show` (xmem.rs:1713-1785): `MapViewOfFile3(..MEM_REPLACE_PLACEHOLDER..)` at the title address | the overlay's own subject: the view is replaced by the pool page after the notice |
| Aliases (`CopyPageMappingsBatchX` through `map_alias`, `map_aliases`) | xmem.rs:1293-1314, :1317-1358 | identity: `physical.slice_at(from)` gives (section, index) and `map` maps that slice at `to` (xmem.rs:1305-1311). No bytes are read or written | works: the same pool page at a second address, as the bridge keys by (section, page) |
| Page moves between sections | none. A slice is (`Arc<Section>`, index) for its whole life; `unmap` re-maps leftover parts with the same indices (xmem.rs:1894-1901) | | none to break |
| Zero-fills of section pages | none. No `write_bytes` or `fill` on a section or a view in `xmem.rs` outside tests | | none |
| `XMemFreePhysicalPages` | xmem.rs:713-725 removes table entries only. Views already shown stay; the `Section` (and `title_memory_section_gone`, xmem.rs:494) goes when the last slice `Arc` is dropped, that is after the last view is unmapped | | the pool run of a section must live until `title_memory_section_gone`, not until the free call. The facade is told at the right time |
| Raw DirectStorage writes | dstorage.rs:1601-1617 | title address | works |

### 2.2 The facade and the shim

| What | Where | Goes by | Overlay |
|---|---|---|---|
| Bottom-of-pipe stores, guarded exchange | bottom_store.rs:44-50 (`exchange`), :98-102 (`write`) | the title address, in process | works |
| Bottom-of-pipe `WriteProcessMemory` fallback | bottom_store.rs:104-123, with the current-process pseudo handle | the title address, through Wine's `NtWriteVirtualMemory` (Wine 11.20 route per note 15 section "Research findings", sourced) | works if the server's write accepts the pool's mapping kind: **unmeasured** (see 2.3). In `wait1` the fallback was used 0 times (**measured**: `wpm_stores=0` in the last `tessera-shim: presents=` line, 1,426,036 guarded) |
| Bridge reads and writes of title memory | pool_bridge.rs `title_read`, `title_write` (`ReadProcessMemory`, `WriteProcessMemory` on the current process) | the title address | the first read (seed) is of Wine's view and is safe. The write of the seed after the overlay, and the read-back check, go to the pool mapping: same caveat as 2.3 |
| Descriptor copy | definitions.rs:460-466 (`copy_simple`) | addresses the title gives; shim-owned descriptor memory | not section memory in the cases named |
| Resource memory zero-fill | definitions.rs:85 | the title allocator's block, by address | works |
| `memcpy`, `memset` of the title | `titlewrite::import` passes them through (titlewrite.rs) | the title address | works |

### 2.3 The native renderer, and one memory-kind risk

`SelfMemory::read` (world.rs:222-250) reads the title with `process_vm_readv` on the process's own pid, and falls back to
`/proc/self/mem` only for `EPERM`, `ENOSYS` or `EACCES` (world.rs:238-246). It reads by address, so it sees the pool page.

**Risk, guess with a measured hint.** The pool memory is an exported dma-buf of the amdgpu driver, mapped with `mmap`
(experiments/pool-scale). In that test, touching every 64 KiB piece left `VmRSS` at 32 MiB (**measured**, pool-scale
README, section b: "VmRSS does not count these mappings"). Pages that the kernel does not count in the resident set are
what a special mapping (`VM_IO` or `VM_PFNMAP`) gives. **Guess:** `process_vm_readv` uses `pin_user_pages_remote`,
which the kernel refuses for such mappings (sourced: `check_vma_flags` in
<https://github.com/torvalds/linux/blob/master/mm/gup.c>, recalled, not re-read for this note). If so, the copy stage would
read 0 bytes from an overlaid slot and take it for unreadable, unmapping it (world.rs:521-526). The same question applies to
`ReadProcessMemory` and `WriteProcessMemory` in the bridge, which Wine serves through the server (`/proc/pid/mem` access,
which has a `vm_ops->access` route that `process_vm_readv` lacks, **guess**). The bridge counts a failed write or
read-back as `mismatch_copy`; if `mismatch_copy` equals `checks` after a boot, this is the cause. A native check with one
exported allocation, `process_vm_readv` and a `/proc/self/mem` read of one mapped piece, answers it in a second; it
allocates GPU memory, so it was not run here.

## 3. Memory the notices do not cover

### 3.1 What the notices see (code)

- `XMemVirtualAlloc`: `title_memory_allocated` (xmem.rs:172), `title_memory_placeholder` (xmem.rs:175), commit over a
  placeholder (xmem.rs:129). The title's `VirtualFree` is overridden (`title_virtual_free`, xmem.rs:1992) and noticed.
- Physical pages: section, views, unmaps (section 2.1).
- **Not noticed:** `XMemAllocDefault` and `XMemFreeDefault` (xmem.rs:320-374) allocate with Rust's global allocator
  (`alloc`, xmem.rs:~340) and free with `dealloc`, with no notice. Their own `shortcut` comment says the host heap's
  addresses lie above 2^40 (xmem.rs:332-336), outside the 2^40 span that note 31 section 3.1 proposes for the mirror.
  Every other kernel32 memory call of the title (`VirtualAlloc`, `HeapAlloc`, `MapViewOfFile`, `NtAllocateVirtualMemory`)
  passes to the host untouched (note 31 defect 11; the HLE exports only `VirtualFree` of them, xmem.rs:2007).
- The title does supply its own allocator: **measured**, `xmem allocation hooks found=true` in `runwait1-tessera-013709.log`
  (line 72; `awk '/xmem allocation hooks/'` on the log). `XMemAlloc` therefore calls the title's routine and not
  `XMemAllocDefault` (xmem.rs:296-306). Which calls that routine makes is **not in any log**.

### 3.2 What the title asks for through `XMemVirtualAlloc` (measured, `runwait1-tessera-013709.log`)

The HLE prints one line per class (protection, kind, flags) at the 1st, 2nd, 4th, 8th call (xmem.rs:195-208), cumulative
size in MiB. The run's log has 11 such lines (`awk '/title memory asked for/' <log>`), none past 2 calls, so
**every class had at most 3 calls in 225 s** (a third call prints nothing). Summed from the last line of each class:

| Kind | Calls per class | Size asked, MiB | What it is |
|---|---|---|---|
| reserve + placeholder (0x42000) | 1 each | 24,576 and 24,576 (two address windows), 6,236, 185 | virtual windows the title fills by mapping physical pages; 6,236 and 185 equal two of the three sections of the old census |
| commit with write watch (0x203000) | 1 or 2 | 1,172 + 2,199 + 1,735 + 20 + 18 + 33 + 50 = 5,227 (a lower bound) | ordinary private memory |

The resident private figure at the end of the same run is 2,512 MiB (**measured**, `FROM_S=130 sh tools/run-summary.sh
<log>`, last bucket), so less than half of the 5.2 GiB asked is touched, and that figure also holds the shim, the HLE and
Wine's own heaps.

So the title's GPU-visible memory comes from three places: physical-page views inside the big placeholder windows (the
overlay's subject); the 5.2 GiB of private commits (noticed, not overlaid by step A); and whatever its own allocator takes
from calls the notices do not see.

### 3.3 Which GPU-read allocations sit where (existing measurements, other builds)

- **Buffers, run 22 census (sourced: knowledge/04 section 4.2; old build, one moment):** 3,398 buffers, 1,025 MB. Whole in
  private memory 286 MB (28 %). In runs of section pages 417 MB (41 %). Scattered over several places 320 MB (31 %; the
  note does not say whether those places are views or private). So section pages cover **41 % to 72 %** of buffer bytes.
- **Slots mapped in the recorded frame (sourced: note 07, trace 2 page table):** 267,827 slots, 241,966 physical (90.3 %) and
  25,861 private (9.7 %). By slot count, not by bytes the GPU reads; textures dominate it (22.4 GiB of textures described
  against 1.0 GiB of buffers).
- **Resources are created at title addresses** (note 24: 49,053 of 49,067 at an address, 14 committed; note 07: 3,963 of
  3,975 buffers at a title address). The address says nothing about the kind of page under it. The trace marks every page
  id as private (top bit) or physical (note `docs/trace-format.md` section 5.2), so the split of the bytes a draw names can be
  computed offline from the trace, on CPU, without a run. That was not done here (the tools that read the 9 GiB trace are
  `tessera-replay` and `tessera-trace`, and no built `tessera-trace` was found).
- **Descriptors:** the view heap is 1,245,184 slots of 32 bytes (about 38 MiB, 608 pages, notes 07 and 13). Whether the
  title's heap memory is physical pages, a private commit or the shim's allocation is **not established** in any note
  (note 31 section 3.5 defers it).
- **Command-list memory and definitions** are allocated by the shim with Rust's allocator (list.rs:780,
  definitions.rs:48) and are not title memory the GPU reads.

### 3.4 The copy stage's share: what the logs allow, and a correction

The only live log with the stage's counters is `runlive1-tessera-203613.log` (3 lines, presents 1 to 3, 0 to 1 draws issued,
resident 1.0 GiB: a menu or load scene). **Measured**, `awk '/copy stage/' <log>`:

| Present | slots staged (cum.) | read | unchanged | copied | zero | time (cum.) |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 2,973 | 2,973 | 0 | 166 | 2,807 | 167 ms |
| 2 | 3,584 | 3,584 | 605 | 172 | 2,807 | 185 ms |
| 3 | 6,547 | 6,547 | 3,564 | 176 | 2,807 | 260 ms |

**Correction.** `stage_stats()` returns running totals (world.rs:469-471; `st.ns += ..` at :498 and `stats.slots += 1` at
:487 are never reset), and the line prints them as they stand (live.rs:844-865). The "167 to 260 ms" quoted in STATE.md,
note 15 and note 31 is therefore the total up to presents 1 and 3, not a figure per frame. Per present the increments are
167, 18 and 75 ms for 2,973, 611 and 2,963 slots, that is 56, 29 and 25 us per slot staged (read, hash, and a copy of
about 5 % of them). The scene had 0 to 1 draws issued, so it says little about gameplay. The saving of step B has to be
stated per slot named, not per frame, until a gameplay run prints deltas.

**What cannot be known without a run:** which of the slots the stage reads a frame lie under an overlaid view, and how
many named slots there are per submission in gameplay (the stage works once per submission, and the title makes 23 `Execute`
calls a frame, **measured** in `wait1`: the ledger line `Execute 1.56 ms 23.0 calls`). The counter that shows it is in the
list at the end: named slots split by "inside a pooled view" and "not".

## 4. Memory budget

### 4.1 What the HLE creates (code) and what Wine does with it (sourced and measured)

- Each `XMemAllocatePhysicalPages` call creates one pagefile-backed section:
  `CreateFileMappingW(INVALID_HANDLE_VALUE, .., PAGE_READWRITE | SEC_COMMIT on Wine / SEC_RESERVE elsewhere, size)`
  (xmem.rs:653-662). The HLE's comment says that under Wine a committed section is a sparse file, free until touched
  (xmem.rs:655-658).
- Sections in the old census: 6,236, 710 and 185 MB (sourced, knowledge/04 section 4.2), 7,131 MiB in all (6.96 GiB). Wine's
  anonymous section is a `memfd_create("wine-mapping")` file in Wine master 11.22 (sourced, knowledge/03 section 5, from the
  source); on 11.20 the test control found that the section's file cannot be sealed, `EPERM` (measured, knowledge/03 section
  4.1, 2026-11-25). The section's pages are shared memory (`Shmem` in `/proc/meminfo`) and stay in memory until the file's
  pages are removed or the last reference goes.
- **Overlay and the file.** `mmap(MAP_FIXED)` replaces the mapping at the address and leaves the file's pages in the file
  (sourced: <https://man7.org/linux/man-pages/man2/mmap.2.html>, MAP_FIXED discards the old mapping only). The HLE's
  kept view of the whole section (xmem.rs:418) is a second mapping that keeps every touched page referenced anyway while
  the section lives (xmem.rs:476-496).

**So the answer to the question is: the section's pages stay resident, and the pool pages are a second copy.** Unmeasured on
this machine, because the pool has never run with the title; the measurement is in section 4.4.

### 4.2 What tonight's null-renderer run held (measured)

`FROM_S=130 sh tools/run-summary.sh <work>/poc/runwait1-tessera-013709.log`, memory column:

| Bucket | Resident (MiB) | Private (MiB) | Difference (MiB) |
|---|---:|---:|---:|
| 0-30 s | 2,356 | 1,904 | 452 |
| 30-60 s | 6,910 | 2,486 | 4,424 |
| last (210-240 s) | 7,590 | 2,512 | 5,078 |

The resident figure grew by 4,554 MiB between the first and second bucket and the private figure by 582 MiB, so 3,972 MiB of
growth was not private. **Guess:** it is section pages touched by the title's loads (the load phase, with 0.4 to 31 draws a
frame, is where `streaming` spans run). The 5,078 MiB difference at the end also holds the image, libraries and Wine's
files, whose share is unmeasured. Machine now, with no game running (**measured**, `grep -E '^(Shmem|MemTotal|MemAvailable):'
/proc/meminfo`): `Shmem` 87 MiB, `MemTotal` 31.3 GiB, `MemAvailable` 18.7 GiB, swap 8.4 GiB used (`free -m` earlier in the
session: 8,882 MiB).

### 4.3 Bound on the peak with the pool on, and the cheapest way not to hold both

- **Upper bound, no release:** resident today 7.59 GiB, plus a pool page for every section page ever overlaid, at most the
  sections' size, 6.96 GiB: **14.5 GiB** for the title. With the machine's other use at the same moment (12.9 GiB used in
  the earlier `free -m` with swap in use) that is 27.4 of 31.3 GiB, 3.9 GiB spare. Not a failure, but no slack for a second
  copy of anything else.
- **Pool pages can exceed the resident section pages.** The first overlay of a page copies its section bytes into the pool
  page even when they are all zero (pool_bridge.rs `views`: every unseeded page of a view is read, copied and counted in
  `seeded_pages`), so an untouched section page costs a resident pool page. Skipping the write of an all-zero page costs
  one scan and avoids that if fresh pool memory reads zero (**guess**: the driver clears fresh allocations; unmeasured here).
- **Cheapest release of the second copy:** after a page is seeded and no later write to the file is expected, drop the
  file's page with `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)` on the section's file (sourced:
  <https://man7.org/linux/man-pages/man2/fallocate.2.html>; shmem and memfd support it). The file descriptor comes from
  `wine_server_handle_to_fd` on the section handle, which knowledge/03 section 1.4 records as reachable from the Wine process
  (measured there). Three conditions, each a test: (a) no title view of that page may remain on Wine's own mapping (a page
  whose overlay failed would then read zero), (b) it contradicts the remedy B of section 1.4, which keeps the file as the
  truth while a page is unshown, so B must write the copy back to the file's page first, and (c) the HLE's kept view will
  fault a fresh zero page back in at the next DirectStorage write, so a hole punched once is refilled by every page-list
  write (that refill is what remedy A reads, and the facade can punch the hole again after copying).
- **If B is not built, the cheapest release is to stop holding the file's copy at all:** not available, because the HLE
  creates the section (section 1.4, last paragraph).

### 4.4 Pool pages may not show in the resident figure

In pool-scale, 10 GiB of dma-buf pieces, all touched, left `VmRSS` at 32 MiB (**measured**, README section b), and system
heap usage rose by the allocation (MemAvailable 15,199 to 7,326 MiB for 10,240 MiB, section a). So the run summary's
`rss=` column will not show the pool. The double count shows in the system's `Shmem` (the section files) and `MemAvailable`
(the pool), not in the process's resident figure.

## 5. `vm.max_map_count`

- **Limit, measured:** `sysctl vm.max_map_count` gives `vm.max_map_count = 1048576`.
- **What the game holds now, sourced:** 32,800 to 43,400 mappings in the old build's runs U (knowledge/03 section 1.4). No
  tessera log records the count. The old census had 61,293 views and 32,800 to 43,400 mappings, fewer, so Wine's adjacent views of
  one section merge in the kernel (**guess**: file-backed shared mappings with consecutive file offsets do merge).
- **Added by the overlay:** one mapping per 64 KiB page shown, aliases counted separately. The recorded checkpoint shows
  241,966 physical slots (sourced: note 07). That is 23.1 % of the limit by itself and 27.2 % with the old 43,400
  (arithmetic: 241,966 + 43,400 = 285,366 of 1,048,576). The pool-scale test made 163,840 pieces and measured 164,072 lines
  in `/proc/self/maps` (**measured**, README section b), so 1 line per piece with a base of 232.
- **Merging of adjacent pool pages:** two neighbouring VMAs merge when the file is the same, the file offsets are consecutive and
  the flags match. Whether they do for these mappings is **unmeasured**: pool-scale mapped its pieces in shuffled order, so its
  164,072 lines show nothing about it. **Guess:** mappings of a driver dma-buf are special (section 2.3's hint) and the
  kernel does not merge special mappings, which gives 1 line per page regardless of order. Measured example of the order in
  a title reservation: 5 consecutive 64 KiB slots show pool pages with no two consecutive (note 24 section 1, one example).
  Note 31's rule "pool page i = run.first + i for section page i" makes the pool pages of a run of consecutive section
  slots consecutive, so merging could apply to a title view of consecutive slices, but only if the kernel merges these
  mappings and only along consecutive section indices at consecutive addresses.
- **Verdict:** the limit holds with a factor of 3.7 to 4.3 to spare on the recorded scene even with no merging. It would
  fail at the kernel default of 65,530 (the pool-scale README says so). Count it anyway: `wc -l /proc/<pid>/maps`.

## 6. Cost model for the overlay on the remap path

### 6.1 Inputs

- **Measured, `wait1` ledger, last 600 presents** (`FROM_S=130 sh tools/run-summary.sh`, frame 18.6 ms, indexed server):
  `CopyPageMappingsBatchX` 1.22 ms a frame at 0.4 calls, 3.1 ms a call. `span:the_title's_XMemMapPhysicalPages` 1.41 ms a
  frame at 38.8 calls, 36 us a call.
- **Measured, pool-scale (native, class E):** one `mmap(MAP_FIXED)` of a 64 KiB piece 2.7 to 2.8 us; one more mmap 3.1 to
  3.4 us; `munmap` of a random piece 3.5 us; first touch of a piece 4.7 us; with a second thread churning mappings,
  `mprotect` went from 2.0 to 5.0 us (a 2.5 times rise). Sequential CPU write 6.75 GB/s (class E), 4.09 GB/s (class D),
  from knowledge/03 section 3.
- **Sourced, old build:** a single-page remap cost 0.03 to 0.06 ms in Wine with the index on (run V). Remap counts in a
  usual frame: 54 maps and 58 unmaps in the checkpoint scene; 780 to 1,030 in a long frame; 4,736 at worst (knowledge/04
  section 4.2).
- **Not in any log:** pages per call of either entry (note 30 section 7; `VICTORY_DSTORAGE_LOG` prints it, see below).

### 6.2 What the overlay adds

The HLE still performs every Wine call (note 30 section 1.2), so **nothing on the remap path becomes cheaper**. Per page
overlaid, the bridge adds: one `mmap` (2.75 us); later, Wine's unmap of the view now runs through one mapping per page
instead of one (up to one `munmap`-sized 3.5 us each, an upper bound); and, if remedy B is built, two 64 KiB copies (about
10 to 16 us each at the measured write speeds, so 20 to 32 us). First touch is a cost of the Wine view too and is not
counted as added.

Pages per frame is the unknown. Four rows, the first anchored on the old census, the last on its worst frame:

| Pages overlaid per frame | System calls only (2.75 us) | with Wine's unmap through many mappings (6.3 us) | with remedy B, copies both ways (about 32 us) |
|---:|---:|---:|---:|
| 50 | 0.14 ms | 0.32 ms | 1.6 ms |
| 200 | 0.55 ms | 1.3 ms | 6.4 ms |
| 800 | 2.2 ms | 5.0 ms | 26 ms |
| 4,736 | 13 ms | 30 ms | 150 ms |

For scale: tonight's whole page-mapping time is 2.6 ms a frame (1.22 + 1.41, summed over threads). Per page, Wine's own
cost is 30 to 60 us (sourced). So the system calls add 5 to 21 % to that, and remedy B adds 50 to 100 % and more.
**Guess** for the usual frame: `wait1`'s 38.8 map calls and 0.4 batch calls fit the old census (about 54 maps and 58
unmaps) only if most calls map one to a few pages, which puts the usual frame in the first row.

### 6.3 What would have to be true for the overlay to cost more than it saves

The saving is the copy stage (section 3.4: 25 to 56 us per slot staged, 23 submissions a frame). Writing O for pages overlaid
per frame, M for slots staged per frame, c for the overlay's cost per page and s for the stage's cost per slot:
the overlay loses when `O * c > M * s`.

- With c = 6.3 us and s = 25 us: when O exceeds 4 M.
- With c = 32 us (remedy B) and s = 25 us: when O exceeds 0.8 M.
- M is unknown. The third live line staged 2,963 slots in one submission. If gameplay stages a few thousand a frame, the
  break-even O is thousands of pages without remedy B, which only the bursts reach (780 to 4,736 maps in the worst frames).
  With remedy B, 800 pages a frame already gives 26 ms against a stage that could be anywhere from 0 to hundreds of ms.
- **Placement matters more than the sum.** The stage runs on the renderer thread. The overlay runs inside the title's mapping
  calls, under the HLE's `PHYSICAL` lock (note 30 section 2), and the presenting thread spends 17.1 of 18.6 ms waiting for other
  title threads (`wait1`, measured). If a mapping thread is among those waited for (unmeasured, note 30 section 7), added
  time there lengthens the frame one for one; if not, it costs CPU only.
- Mapping contention: a mapping thread raising `mprotect` from 2.0 to 5.0 us (measured, pool-scale) is the size of the effect
  on the title's other threads, which fault and protect at 17,000 faults a second (knowledge/04 section 4.2). Multiply the
  system-call column by 2.5 for a churning process.
- The overlay also needs the stage to be gone. With the stage still running for ranges that failed to overlay, savings
  scale down by the share of failures (the counter `pool_bytes_on_wine` of the bridge).

## 7. What the first pool run must log

1. **Pages per call, both entries, and Wine calls per page.** Run the HLE's own `VICTORY_DSTORAGE_LOG=<file outside the
   tree>` in a separate run (note 30 section 6, item 1; the file may hold title data and stays out of notes). It prints per
   second: calls, pages, ms, longest call, wait for `PHYSICAL`, and the alias copies. Needed for every row of section 6.
2. **`VICTORY_STREAM_NOTICE=0` in the launcher**, and the counter `kernel_writes_on_pool` split by `pages` true or false, so
   page-list writes onto overlaid pages are counted apart from raw writes (section 1.3). The bytes of each, per second.
3. **The hole of remedy B, as a counter without a repair:** pages whose section bytes changed between their last unshow and
   their next overlay (a checksum of 64 KiB each time, section 1.4 case C), and the count of overlays of an already seeded page.
4. **The mismatch counters by cause:** `mismatch_copy` against `checks` (a total failure points at the memory kind of
   section 2.3), and `mismatch_race`.
5. **A native check of the memory kind** (outside the title, one exported allocation, no draw): does `process_vm_readv`
   read a mapped piece, and does `/proc/self/mem`? Needs the user's go for GPU memory use.
6. **`/proc/<pid>/maps` line count and `Shmem`, `MemAvailable`, `MemFree` from `/proc/meminfo`, once a second for the first
   minute and every 30 s after**, beside the run summary's `rss=`. The pool's bytes (allocated and touched) from `POOL_STATS`.
   Needed for sections 4 and 5; the resident figure alone will not show the pool (section 4.4).
7. **Bytes seeded, split by all-zero or not**, to size the pool against the section (section 4.3).
8. **Counts of the title's other memory calls**, through the facade's import wrapper (`titlewrite::import`, the route that
   `waits.rs` already uses for the title's waits), for `VirtualAlloc`, `VirtualAlloc2`, `NtAllocateVirtualMemory`,
   `HeapAlloc`, `HeapCreate`, `MapViewOfFile`, `MapViewOfFile3`, with calls and bytes per second. Settles defect 11 and the
   size of the unnoticed share (section 3). Applies only to imports the title binds by name through the HLE.
9. **Overlay time:** the bridge's `pool_bridge_ms` and `pool_bridge_ms_presenting` per frame, with calls per frame, so section 6
   reads off the run. Add the time spent holding `PHYSICAL` inside the notices.
10. **Bytes on Wine's views against bytes on the pool** (`pool_bytes_on_wine`, `pool_bytes_on_pool`) at the end of every
    minute, and the failure reasons. This bounds the share of physical-page memory that stays on the old path.
11. **For step B, in the copy stage:** each staged slot classified "inside a pooled view" or not (`is_pooled(at)`), and the
    per-present deltas of `StageStats`, not the totals (section 3.4). With the title in gameplay with draws.
12. **Offline, CPU only, no run:** the split of bytes named by draws, by page id kind (private against physical), from the
    recorded trace, to replace the bounds of section 3.3 with one number.
