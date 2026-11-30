# sparse-queue: what limits `vkQueueBindSparse` on RADV, and can bursts be kept off the frame?

Question: the sparse mirror of docs/architecture.md 5.3 / decision D13 costs 45 to 50 us a bound page and the call
holds the pool's one queue (4,096 binds: 180 to 200 ms). The title makes about 110 mapping changes in a frame and
bursts of thousands. What limits the bind, and what makes a burst not stall a 33 ms frame?

Run on 2026-11-28: RX 6800 (RADV NAVI21), Mesa 26.2.5, kernel 7.2.15. Labels: **measured** (command and output
here or in `results/`), **sourced** (Mesa file and function, text in `results/mesa-excerpts.txt`), **guess**
(my inference, not tested). Every timing is three runs, values listed.

**Load caveat (measured, late).** Other work ran on the machine during parts of this session. `uptime` showed a load
average of 10.6 and `gpu_busy_percent` 86 while `results/raw.txt` was being produced (about the time of its section 2);
I did not record load during the earlier runs. Numbers in section 2 of `raw.txt` are about 40% higher per bind
(fam0 68 us against 49 us in section 1 of the same file). Every comparison below is made inside one section, with its
control in the same section, and the ranking never changed between the two windows. Absolute values are not exact.

## Commands

```
export OUT="$(mktemp -d)"
./build.sh                      # gcc ... -lvulkan
./run_all.sh > "$OUT/raw.txt"  # every measurement of sections 1 to 3 and 6 (about 8 minutes)
VK_LOADER_LAYERS_DISABLE='*' ... # set by run_all.sh: the lsfg layer prints loader errors otherwise
# Rust side (the pool, with the options this work added):
cargo test -p tessera-pool                                        # all tests
TESSERA_COST=1 cargo test --release -p tessera-pool --test sparse_queue frame_cost_table -- --nocapture
TESSERA_BIG=1 TESSERA_BIG_GIB=10 cargo test --release -p tessera-pool --test sparse_queue ten_gib -- --nocapture
```

`sparse_queue.c` modes: `info`, `cost` (N binds, bind/rebind/unbind, 3 runs), `big` (one entry of N pages), `chunks`
(binds in chunks with sleeps), `conc` (draw-like load on fam 0 with bind bursts on another queue), `holes`, `copy`.
The `user`/`sys` columns are `RUSAGE_SELF` (all threads) around the `vkQueueBindSparse` call; `voluntary-sleeps` is
`ru_nvcsw` over the call.

## 1. Where the time goes

### 1a. The bind is one kernel ioctl per bind entry, twice with residency plus shader usage (sourced + measured)

- **Sourced.** `radv_sparse_buffer_bind_memory` (src/amd/vulkan/radv_queue.c) calls `radv_bo_virtual_bind` once per
  *merged* range; `radv_amdgpu_winsys_bo_virtual_bind` -> `radv_amdgpu_virtual_bo_map` (winsys/amdgpu/radv_amdgpu_bo.c)
  makes one `radv_amdgpu_bo_va_op(..., AMDGPU_VA_OP_REPLACE)` call, which is one `DRM_AMDGPU_GEM_VA` ioctl; and **a second
  one for the "LOW" address space when the buffer has `emulate_sparse_residency`**. `radv_create_buffer` (radv_buffer.c)
  sets that flag when `has_smem_with_null_prt_bug` (true for every GFX level except GFX9 up to GFX12, ac_gpu_info.c;
  this card is GFX10.3) and the buffer has `SPARSE_RESIDENCY` and `UNIFORM_BUFFER`, `STORAGE_BUFFER` or
  `SHADER_DEVICE_ADDRESS` usage. The pool's mirror has residency and both usages.
- **Measured: ioctl count** (`strace -f -e trace=ioctl`, ioctl `0x64/0x48` = `DRM_COMMAND_BASE + DRM_AMDGPU_GEM_VA`;
  difference between N=4096 and N=1024 over 9 calls, per entry and call). Command: last block of `run_all.sh`.

  | residency | UNIFORM+STORAGE usage | pattern | `GEM_VA` ioctls per bind entry |
  |---|---|---|---|
  | yes | yes (today) | scattered | 2.00 |
  | yes | no | scattered | 1.00 |
  | no | yes | scattered | 1.00 |
  | yes | yes | runs of 8 pages | 0.25 (= 2 per 8-page run) |

- **Measured: time per page, 4,096 scattered binds, fam 0** (`cost 0 0 <resid> <usage> 4096 scat 1 0`, us per page for
  bind / rebind / unbind, three runs each, raw.txt section 1):

  | residency | UNIFORM+STORAGE | bind | rebind | unbind |
  |---|---|---|---|---|
  | yes | yes | 50.2 / 48.6 / 48.6 | 46.2 / 44.8 / 46.0 | 71.5 / 69.1 / 68.7 |
  | yes | no | 21.6 / 23.7 / 24.1 | 22.5 / 22.0 / 22.6 | 33.4 / 33.9 / 33.6 |
  | no | yes | 21.0 / 24.3 / 23.9 | 22.6 / 23.7 / 21.9 | 34.4 / 33.5 / 34.0 |
  | no | no | 21.3 / 24.2 / 24.1 | 24.8 / 22.4 / 22.9 | 35.4 / 34.8 / 34.4 |

  So the cost of "residency" the first experiment measured is not residency: it is the **second ioctl that RADV adds
  for buffers that might be read by shaders as uniform or storage buffers**. Residency with only transfer, vertex,
  index and indirect usage costs the same as no residency. Unbind costs 1.5 times a bind in both cases.
- **Measured: user space is not the cost.** For the 4,096-bind call (today's config): wall 220 ms, `user` 4 ms,
  `sys` 77 ms (`cost 0 0 1 1 4096 scat 1 0`, line "bind", three runs: user 4274/4322/0, sys 79595/78410/83655 us).
  The rest, about 140 ms, is the thread sleeping: `ru_nvcsw` over the call is 16.4 to 16.7 thousand, about 4 sleeps per
  bind, 2 per ioctl. Per ioctl: about 9 us CPU in the kernel plus about 16 us asleep.
- **Guess (not measured).** What the ioctl sleeps on is not visible without root (`/proc/<pid>/stack` is denied,
  `perf_event_paranoid` is 2, no kernel tracing). My guess is a wait for the previous page-table update (a GPU or
  SDMA job) to finish before the next one can be submitted. The next measurement is consistent with it but does not prove it.
- **Measured: back-to-back is slower than spaced out.** 1,024 binds, fam 4 (`chunks 4 0 1 1 1024 <chunk> <gap_us>`,
  us per bind inside call+fence): chunk 4096 (one call) gap 0: 58.6/57.0/57.1; chunk 16 gap 0: 51.4/58.2/57.8; chunk 16 gap 1000:
  30.5/33.8/34.6; chunk 64 gap 2000: 32.3/31.6/31.9; chunk 1 gap 50: 69.1/74.9/77.4. (The same test in the quiet window,
  4,096 binds: 54 us back to back; 13.6 us with chunk 16 gap 1000; I did not keep that raw output, only the printed
  lines in this session: 12.5 to 13.6.) The cost per bind is not a constant of the call.

### 1b. Cost scales with the number of merged bind entries, not with pages, memory objects or binds alive

All `cost 0 0 1 1 ...`, us per page, bind, three runs (raw.txt section 1):

| case | per page | whole call |
|---|---|---|
| 4,096 scattered (nothing adjacent) | 50.2 / 48.6 / 48.6 | about 200 ms |
| 4,096 adjacent pages and adjacent pool pages (`seq`) | 0.14 / 0.15 / 0.14 | 0.6 ms |
| 4,096 pages as 512 runs of 8 (`runs8`) | 9.6 / 9.7 / 9.5 | 39 ms |
| 4,096 scattered, 16 memory objects | 51.4 / 50.1 / 48.7 | |
| 4,096 scattered, 16,384 binds already alive | 48.7 / 48.4 / 53.9 | |
| 4,096 all onto one pool page (`zero`) | 47.5 / 48.0 / 48.3 | |
| N = 1 / 16 / 256 / 1,024 scattered | 73-129 / 68-162 / 62-68 / 66-74 (loaded window) | |

- One entry of 16,384 pages (1 GiB): 2.4 / 2.2 / 2.3 ms (`big 0 0 1 1 16384`, first quiet run) and 2.8 / 2.8 / 3.1 ms
  (raw.txt); without residency 0.4 ms. 4,096 pages: 0.27 / 0.70 / 0.77 ms; 512 pages 0.42 / 0.07 / 0.13 ms.
- Merging is done by the driver as well: `radv_sparse_buffer_bind_memory` merges contiguous entries inside one call
  (sourced), and the pool merges before it calls (`Mirror::stage`). **For the title's likely pattern of allocating
  runs, merging saves almost everything**: a run of 8 pages costs about one bind (75 us) instead of 8 (400 us). The
  saving depends entirely on how many *runs* the title makes, not on pages. No measurement of the title's real run
  length distribution exists in this work; the old census numbers are not available here.
- Distinct memory objects and bindings alive do not matter (rows 4 and 5). Unbinding while 16,384 binds are alive was
  slower: 158 / 162 / 202 us per page against 71 / 69 / 69 us (guess: more page-table entries to clear).

## 2. Queues

- Queue families (measured, `sparse_queue info`; `vulkaninfo` agrees):

  ```
  family 0: count 1 GFX COMPUTE TRANSFER SPARSE
  family 1: count 4 COMPUTE TRANSFER SPARSE
  family 2: count 1 (video decode)   family 3: count 1 (video encode)
  family 4: count 1 SPARSE            <- a sparse-binding-only family
  ```

  With `RADV_PERFTEST=transfer_queue` a family `TRANSFER|SPARSE` with 2 queues appears too (not tried).
  Family 4 exists because RADV has a dedicated sparse queue when the kernel has timeline syncobjs (sourced:
  `radv_dedicated_sparse_queue_enabled`, radv_physical_device.h).
- **Measured: where the call returns** (`cost <fam> <q> 1 1 4096 scat 1 0`, `vkQueueBindSparse` call time for 4,096
  binds, three runs; section 2 of raw.txt, loaded window):

  | queue | call returns after | call + fence |
  |---|---|---|
  | fam 0 q 0 (graphics) | 281 / 292 / 278 ms | same |
  | fam 1 q 0 (compute) | 288 / 271 / 275 ms | same |
  | fam 1 q 1 | 403 / 586 / 224 ms | same (noisy) |
  | **fam 4 q 0 (sparse only)** | **76 / 19 / 18 us** | 227 / 226 / 229 ms |

  On fam 0 and 1 the call does the work in the caller; on fam 4 it returns at once and the work happens elsewhere
  (`user` 7 us, `sys` 72 us in the caller; `voluntary-sleeps` 0). Sourced for fam 4: `radv_queue_sparse_submit`
  (radv_queue.c) says "we have to make sure the queue always has its submission thread enabled". My explanation for
  fam 0 and 1 blocking is a guess (same function for them is `radv_queue_submit`, which calls
  `radv_queue_submit_bind_sparse_memory` first; why the runtime does not defer it is not measured).
- **Measured: a second queue does not stop the slowdown of drawing.** `conc <fam> <q> 1 1 4096`: queue A (fam 0 q 0)
  submits a command buffer of 5,000 small `vkCmdCopyBuffer` regions and waits for its fence, in a loop for 2 s. Alone,
  then with a second thread binding 4,096 scattered pages in a loop on queue B. (The 5,000-draw test of
  `tests/draw.rs` uses real draws; this load is copies, so only the contention is shown, not draw cost.)

  | | submits/s | mean | p99 | max |
  |---|---|---|---|---|
  | A alone (B = fam 4) | 2356 / 2327 / 2311 | 424 / 430 / 433 us | 824 / 879 / 860 us | 18.5 / 2.8 / 2.3 ms |
  | A with B = fam 4 binding | 57 / 74 / 74 | 17.4 / 13.5 / 13.5 ms | 26.3 / 17.9 / 18.8 ms | 27.2 / 18.5 / 23.1 ms |
  | A alone (B = fam 1) | 2407 / 2424 / 2377 | 415 / 412 / 421 us | 746 / 754 / 779 us | 17.0 / 2.0 / 2.0 ms |
  | A with B = fam 1 q 0 binding | 100 / 84 / 71 | 10.0 / 11.9 / 14.1 ms | 25.9 / 16.8 / 17.2 ms | 28.0 / 16.8 / 19.9 ms |

  Drawing slows by 25 to 40 times while binds run, on a different family or queue. **A second queue lets the CPU
  thread go on and lets the GPU command stream be queued, but a draw submission still takes 13 ms while a burst runs.**
  Guess: the `vkQueueSubmit` ioctl and the `GEM_VA` ioctls of the same process contend for a lock in the kernel's VM
  (the submit is blocked by the back-to-back bind ioctls); not measured, nothing else in the data separates the causes.
- **Measured: pacing the bind thread fixes the contention.** Same test, B = fam 4, 4,096 binds sent as chunks (`conc 4 0 1 1 4096 <chunk> <gap_us>`):

  | chunk, gap | submits/s | mean | p99 | max | burst takes |
  |---|---|---|---|---|---|
  | 256, 0 | 78 / 75 / 74 | 12.8 / 13.3 / 13.5 ms | 22.8 / 16.0 / 16.4 ms | 24.5 / 16.2 / 18.2 ms | 224 ms |
  | 64, 0 | 77 / 82 / 82 | 12.9 / 12.2 / 12.2 ms | 21.1 / 17.4 / 16.1 ms | 22.7 / 17.7 / 17.2 ms | 183-202 ms |
  | 64, 2000 us | 82 / 84 / 86 | 12.2 / 11.9 / 11.7 ms | 19.0 / 14.9 / 15.5 ms | 19.9 / 15.6 / 15.8 ms | 183-201 ms |
  | **16, 1000 us** | **810 / 959 / 946** | **1.24 / 1.04 / 1.06 ms** | 7.9 / 2.4 / 2.1 ms | 12.3 / 4.2 / 4.0 ms | 286-334 ms |

  A burst of 4,096 binds paced as 16 binds and a 1 ms sleep takes 290 to 330 ms (9 to 10 frames) and costs the drawing
  queue about 1 ms a submission instead of 13 ms. The bind work is unchanged; it is spread. (With chunk 64 and gap 2 ms
  the draw rate does not recover: a chunk of 64 binds is long enough, about 3 ms, to block a submission; guess.)
- **Correctness across queues** (measured, `cargo test -p tessera-pool --test sparse_queue`): binds on fam 4, then a
  submission on fam 0 that waits on the bind's binary semaphore, reads every page right (all 16 option combinations of
  `every_option_combination_shows_the_title_pages`, and `a_paced_burst_goes_on_beside_drawing_and_the_data_is_right`
  with 2,048 pages). The buffer is `SHARING_MODE_EXCLUSIVE`; no validation layer is installed, so "right data on this
  driver", not "valid by the letter of the specification" (same limit as sparse-mirror).

## 3. Residency alternatives

- (a) **No residency, holes bound to one zero memory object.** A bind maps a memory range of the same size as the
  resource range (spec: `memoryOffset + size` must lie inside the allocation), so one small page cannot repeat over a
  large hole. A 1 GiB memory object can be bound to 1 GiB pieces of the range, with `SPARSE_ALIASED` (the pool sets it).
  Measured (`holes <resid> 1 <GiB>`, three runs): 256 GiB of holes in 256 binds of 1 GiB, no residency: 202 / 259 / 257 ms
  (0.8 to 1.0 ms a GiB); with residency (emulated): 64 GiB in 260 / 258 / 256 ms (4.0 ms a GiB), so 256 GiB would be
  about 1 s (extrapolation). The 1 GiB zero object is real memory. **The catch:** the first 64 KiB rebind inside such a
  hole costs 1.14 / 1.07 / 1.10 ms (no residency) and 1.2 / 0.6 / 0.6 ms (residency), 25 to 50 times a normal rebind
  (guess: the large mapping must be split); and unmapping must rebind the hole to zero memory (an unbind is a bind).
  Possible, not attractive. Destroying a 16 TiB buffer that had 256 GiB bound took minutes in one run (not timed).
- (b) **Dense buffers per used region.** Not built. The per-bind cost depends on ioctls per entry (1a), not on which
  buffer the entry is in, so the saving equals "no residency" (about 2x) and it needs the title's regions up front and
  one `gpu_view` buffer per region (a draw whose ranges lie in two regions needs two buffers). (c) is the same: splitting a
  residency mirror into several buffers does not change the ioctls per bind. Neither measured; the argument is from 1a.
- **What halves the cost with no change in design:** create the mirror without `UNIFORM_BUFFER` and `STORAGE_BUFFER`
  (`MirrorOptions::shader_buffers = false`): measured above (21.6 to 24.1 us a page, residency kept). It costs: shaders
  cannot read the mirror as a buffer (vertex fetch, index, indirect, transfer still work). Whether the renderer needs
  uniform/storage reads of title memory through the mirror is the renderer's answer, not mine. The alternative that keeps
  the usage is `mirror_no_residency`, valid only if every page the GPU touches is bound (lazy mode ensures that for the
  ranges it is told about).

## 4. Laziness (implemented: `MirrorOptions::lazy`)

`map` queues nothing; `ensure_bound(address, len)` (and `gpu_view`, which calls it in lazy mode) queues a bind for each
page of the range that is not bound to the page the title has mapped there now; the caller flushes once per submission.
Bound state is kept per slot (what was queued, not what finished).

- **Measured, 8 GiB then 10 GiB class S, shuffled pages, lazy** (`ten_gib_mapped_lazily_then_frames_touching_n_pages`,
  `results/lazy_10gib.txt`, three runs each; "first touch" = ensure + flush + wait until the binds are done; the touched
  pages are N random slots over the whole range, so each bind also needs its own page-table block, which costs more than
  the clustered binds of section 1):

  | pages the draws read | binds | first touch, 10 GiB, recommended | same, no residency (8 GiB) | same pages next frame |
  |---|---|---|---|---|
  | 64 | 64 | 10.2 / 11.6 / 11.0 ms | 6.5 / 5.5 / 5.7 ms | 0.14 / 0.16 / 0.13 ms |
  | 512 | 510 | 77 / 75 / 76 ms | 40 / 45 / 38 ms | 0.21 / 0.22 / 0.22 ms |
  | 4,096 | 3,862 | 434 / 375 / 339 ms | 225 / 174 / 162 ms | 0.51 / 0.53 / 0.52 ms |

  (A second invocation was slower, 12 to 36 ms for 64 pages and 541 / 511 / 406 ms for 4,096, with the mapping step
  also 2.4 times slower: the machine was busy. Both are in `results/lazy_10gib.txt`.) Mapping 10 GiB costs 516 ms of
  `mmap` calls and **no bind**; the eager path flushes the same 131,072 pages (8 GiB) in 6.1 s (47 us a bind).
  Cost per bound page when scattered over 10 GiB: 156 to 200 us (64 pages), 150 us (512), 90 to 110 us (4,096).
- **Whether a fraction of mapped pages is ever read by the GPU as a buffer is not known here.** It decides everything:
  with a draw set of 64 new pages a frame, a burst of 4,736 maps costs nothing at map time and about 4 ms of binds
  when the draws come; with 4,096 new pages a frame it costs as much as the eager path.
- **Behaviour to know:** in lazy mode `gpu_view(address, len)` binds every page of `[address, address + len)`. Do not
  call it with the whole mirror range to get the buffer handle (my own test did, and bound all 16,384 pages; use
  `mirror_range()` and the buffer from a one-page `gpu_view`).

## 5. Unbinds

- Unbind costs 1.5 times a bind (section 1a: 69 us against 49 us; 34 against 22 us).
- **Not needed for correctness** (measured by `every_option_combination_shows_the_title_pages` for all combinations
  with `skip_unbinds`): an unmapped slot that stays bound reads the old page's bytes instead of zeros; a later `map`
  of the slot replaces the bind (eager) or is rebound on use (lazy: the recorded page differs). Pool memory is never
  freed before the pool is dropped (`Pool::drop` destroys the mirror first), so a stale bind is never dangling.
  Reusing a pool page elsewhere needs no unbind of the old slot: the page is bound at both slots, which is harmless
  while nobody reads the old one.
- In lazy mode an unmap of a slot that was never bound queues nothing even without `skip_unbinds`.
- Measured effect in an ordinary frame (54 maps + 58 unmaps, eager): the call-to-ready time drops from 7.5 / 6.9 / 6.9 ms
  to 4.9 / 4.9 / 4.8 ms with `skip_unbinds` (`frame_cost_table`).

## 6. The fallback of 5.3 (runs and a scratch copy), measured at the same scale

`copy <N>`: N scattered 64 KiB pages of a 1 GiB class-S buffer (host-visible cached system memory) copied into a
device-local scratch with one `vkCmdCopyBuffer` region per page, submit and wait (three runs; raw.txt):

| pages | scattered, one region per page | one contiguous region |
|---|---|---|
| 64 (4 MiB) | 457 / 336 / 332 us | 331 / 331 / 332 us |
| 512 (32 MiB) | 4125 / 2396 / 2391 us | 2391 / 2391 / 2390 us |
| 4,096 (256 MiB) | 20444 / 18869 / 18832 us | 18827 / 18827 / 18847 us |

Scattering costs nothing extra; the copy is bound by the host-memory link at 14 GB/s, 4.6 us a page. (Class V pages
read from video memory were 3 to 4 times faster in the sparse-mirror experiment: 216 GB/s plain; not re-measured here.)
**Per page and per frame a copy costs 4.6 us (class S); a bind costs 50 to 150 us once.** A page that is read in
fewer than about 10 to 30 frames is cheaper to copy than to bind (extrapolation from those two numbers; the binds
then also use the kernel, which slows drawing, section 2). A frame whose draws read 512 cold scattered pages needs
2.4 ms of copy against 40 to 77 ms of bind.

## What was implemented in `crates/tessera-pool`

All additive; default behaviour is unchanged (existing tests pass untouched).

- `MirrorOptions { lazy, skip_unbinds, dedicated_queue, shader_buffers }`, `Default` = today's behaviour,
  `MirrorOptions::recommended()` = lazy + skip unbinds + dedicated queue. Passed with `Pool::with_gpu_options` /
  `Pool::new_with_options`. They are not fields of `PoolConfig` because `tessera-native` builds `PoolConfig` field
  by field (`crates/tessera-native/src/lib.rs:100`) and a new field would break it; that crate can switch to
  `with_gpu_options` when it wants the options.
- `Gpu::bind_family`, `Gpu::lock_bind_queue()`: a second device queue on a sparse-only family when the driver has one
  (`TESSERA_NO_BIND_QUEUE=1` turns it off).
- `Pool::ensure_bound`, `ensure_bound_ranges`, `mirror_stats`, `flush_binds_paced(chunk, gap)`.
- `flush_binds_paced`: stages the pending binds (merged), sends `chunk` entries at a time, waits for each chunk, sleeps
  `gap`, holds the pool lock only while one chunk is sent; the last chunk signals the semaphore of `take_bind_wait`.
  Ordinary flushes wait for it (correctness over latency). Meant for background bulk work (eager mode, or a lazy
  burst the renderer chooses to spread), not for binds a draw is waiting on.
- Tests (`tests/sparse_queue.rs`): all 16 option combinations show the title's pages, remap, and unmap
  semantics; lazy counts; skipped unbinds; a paced burst of 2,048 binds on a thread while the main thread keeps
  submitting (112 to 192 submissions meanwhile, slowest 4.7 to 5.7 ms) and every page reads right afterwards; ordering of a
  normal flush after a paced one; the cost table (`TESSERA_COST=1`); the lazy 10 GiB test (`TESSERA_BIG=1`).

### Cost of a frame, measured through the pool (`frame_cost_table`, release build, three runs)

`results/frame_cost_table.txt`. "Ready" = frame start until a synchronised submission that waits for the binds may
run, ms. Ordinary = 54 maps and 58 unmaps plus a draw that reads 64 pages (36 of them cold); burst = 4,736 maps of
fresh slots plus a draw reading N pages. The map calls themselves (mmap) cost 13 to 15 ms for 4,736 pages whatever the
bind mode (2.8 us each); that is in "ready".

| configuration | ordinary, ready | burst + 64 pages | burst + 512 | burst + 4,096 |
|---|---|---|---|---|
| default (eager, graphics queue) | 7.5 / 6.9 / 6.9 | 238 / 234 / 243 | 235 / 237 / 236 | 236 / 236 / 259 |
| eager + dedicated queue | 7.7 / 6.9 / 6.9 | 259 / 260 / 259 | 234 / 256 / 254 | 262 / 257 / 242 |
| eager + skip unbinds | 4.9 / 4.9 / 4.8 | 260 / 259 / 261 | 256 / 260 / 258 | 257 / 238 / 258 |
| eager, no UNIFORM/STORAGE | 4.1 / 3.8 / 4.0 | 125 / 128 / 126 | 124 / 129 / 133 | 125 / 135 / 140 |
| lazy | 4.8 / 4.7 / 5.8 | 17.5 / 19.8 / 18.4 | 57 / 54 / 61 | 264 / 234 / 238 |
| **lazy + skip unbinds + dedicated (recommended)** | **5.1 / 4.8 / 4.8** | **19.8 / 17.3 / 18.6** | **56 / 58 / 59** | **237 / 235 / 234** |
| recommended, no residency | 2.6 / 3.0 / 2.6 | 15.6 / 16.1 / 15.0 | 36 / 35 / 34 | 124 / 126 / 128 |

The dedicated queue alone does not shorten "ready" (in the eager burst it was about 10% longer, 259 against 238 ms; guess: the driver's thread adds latency): the binds still have to finish before the draw. What it removes is
the CPU stall: `ensure + flush` is 0.01 ms instead of 1.1 to 1.5 ms (ordinary) and 0.05 ms instead of 208 to 230 ms
(burst) in the default configuration (columns two of the file). Eager default: the burst's 210 ms is spent in the flush call on
the caller's thread, holding the pool's queue lock.

## What did not work

- **A second queue or family does not keep drawing fast during a burst** (section 2): 2,300 -> 57 to 100 submissions a
  second whichever queue the binds use. Only pacing the binds (16 per call, 1 ms apart) restores it, at the price of a
  longer burst.
- **Wide holes bound to zero memory** (3a): costs 25 to 50 times a normal rebind per first rebind inside a hole.
- **One-bind-per-range tricks**: merging is per contiguous range; scattered pages cannot be merged.
- `holes 1 1 256` (residency, 256 GiB) did not finish its teardown within about 2 minutes; I ran 64 GiB for the record.
- `RADV_PERFTEST=transfer_queue` exposes another sparse family; not tried.
- The seq-pattern ioctl count (strace) showed a constant of about 6,160 `GEM_VA` ioctls per run for the single-entry cases
  that I cannot explain (it is independent of N: 6,179 / 6,200 / 6,272 for N = 64 / 1,024 / 4,096); the table in 1a
  uses only differences between N, which cancel it.

## What this means (and what it does not)

1. The 45 to 50 us is a kernel `GEM_VA` ioctl issued twice per bind entry (sourced and measured), each sleeping about twice,
   not user-space work and not GPU work for the caller. Half of it is a RADV workaround that the usage flags
   switch on.
2. Costs scale with the number of *merged entries*. A title that allocates in runs pays per run.
3. Moving binds to another queue changes who waits (the CPU, not the queue lock) but not the contention: a draw
   submission takes 13 ms while binds stream. Pacing is the only measured fix for that, and lazy binding makes most
   bursts unnecessary.
4. With lazy + no unbinds + the dedicated queue, an ordinary frame costs about 5 ms of which 0.4 ms is the map
   calls (36 cold binds), and a cutscene burst of 4,736 maps costs the 13 ms of `mmap` plus about 4 ms of binds when
   the draws read 64 new pages, about 45 ms for 512 new pages, about 220 ms for 4,096. **The stall remains when a
   single frame reads hundreds of new scattered pages.** Unknown: how many cold pages a real frame reads.
5. For the remaining case the fallback (copy runs into scratch) is cheaper per cold page than a bind, and the pages
   can be bound in the background with `flush_binds_paced` for later frames.
