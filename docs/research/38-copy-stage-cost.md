# 38. The copy stage: cost per slot and who asks (2026-11-29, live run 6)

## Benchmark (CPU only, this machine, run by an agent and repeated by Claude)

`TESSERA_BENCH_RUNS=3 cargo test -p tessera-render --lib --release --offline -- --ignored --nocapture bench`,
anonymous memory, median of 3 passes, per 64 KiB slot:

| Read and hash | us |
|---|---:|
| Buffer 16 bytes past a page boundary (where a `Vec` of that size lands), scalar hash | 20.5 |
| Page-aligned buffer, same loop | 7.1 |
| Aligned, bulk reads resumed after a fault, AVX2 hash (default since `5516e65`) | 4.1 |

With 5 % unreadable slots the old loop cost 15.9 us a slot against 5.0 (it re-read everything after the first
fault in 4 KiB pieces). Rejected, with measurements, in the agent's report: `/proc/self/mem`, fused chunks, an
in-place hash behind a signal guard (ceiling 2.0 to 2.3 us; fragile inside Wine).

## Live run 6 (`5516e65`, one run)

`RUN=live6 MAX_PRESENTS=6000 PRESENT_EVERY=600 sh tools/run-tessera-live.sh`. Log
`poc/runlive6-tessera-121113.log`. **The run ended by itself after about 62 s with SIGSEGV on the `tessera-live`
thread** (core dump 298187, 12:12:17), as the world began to load; kernel log 0 AMD GPU fault lines. Run 3 (before
the texture refresh, the topology rewrite and this read path) went 3.5 minutes into the world without a crash. The
only frame of the stack that resolves in our library is `Gpu::one_shot_waiting` called from
`textures::Uploader::flush`; the unwinding is unreliable (no frame pointers). Cause not established.

Intro, ms per present (run 3 in brackets):

| Presents | Wall | Copy stage | Slots read | us per slot |
|---|---:|---:|---:|---:|
| 121 to 240 | 33.2 to 33.3 (75 to 77) | 23.2 to 24.0 (68) | about 2,990 | about 8 |
| 301 to 720, video refreshing | 47.5 to 54.5 | 29.9 to 32.6 | about 3,500 | about 9 |

- The projection from the benchmark (12 to 20 ms in the intro) was too low: by the test set before the run (over
  25 ms means the projection is wrong) the live cost per slot is about twice the benchmark's.
- Rate in the first intro part: 30 presents/s (wall 33.3 ms: the pacing wait), against 13 in run 3.
- The world was not measured: the crash came first.

Copy stage by call site, per present over the 1,080 presents:

| Site | Slots asked | Slots read | Changed | ms | Largest range |
|---|---:|---:|---:|---:|---:|
| `root_view` | 2,573 | 2,573 | 16 | 22.6 | 2,783 |
| `desc_heap` | 608 | 382 | 2.4 | 3.6 | 608 |
| `tex_refresh` | 543 | 436 | 70 | 4.4 | 127 |
| `vb_bind` | 86 | 15 | 0.1 | 0.1 | 19 |
| `desc_buffer` | 54 | 14 | 14 | 0.3 | 2,784 |
| `ib_bind` | 7 | 6 | 0 | 0.1 | 7 |

One root view a present stages a 2,783-slot (174 MiB) range, because a root view has no length and the rest of its
buffer resource is staged. That is 73 % of the copy stage in the intro.

## The skip predictor's misses (run 3)

Arithmetic from run 5's draw log, not measured on run 3: one of the dispatch's tables advances 0x20000 a present
(two slots), a ring the title writes through, and going back 194 presents from its address at present 200 lands on
slot 1906, the first slot the check reported. The misses are first writes to slots of that ring.

## The run 6 crash, and live run 7 (2026-11-29, 12:30 to 12:33)

Crash of run 6, measured from the core dump by an agent: the fault was in radv's `vkCmdCopyBufferToImage2` on an
image object that was garbage, under `Uploader::flush`; the first frame coredumpctl printed was Wine's signal
handler faulting a second time on our thread. Read in code: the refresh list of `b5638f2` kept images that
`release_resource` had destroyed. Fixed in `bd7e8e4` (a released image is dropped from the refresh, staged and
drawn lists first).

Run 7 (`fd2be12`; same command as run 6; log `poc/runlive7-tessera-*.log`; ended by Claude at about 3.5 minutes;
kernel log 0 lines; no crash, so the fix held through the world load). The player reported a black screen throughout and MangoHud
readings in gameplay of 1 FPS, 1,090 ms, GPU 4 %, CPU 29 %, RAM 23.4 GiB.

Gameplay period (presents 961 to 1020; 12,976 draws and 1,694 dispatches a present), ms per present:

| Wall | Copy stage | Descriptors | Record | Fence |
|---:|---:|---:|---:|---:|
| 1,172 | 514 | 396 | 64 | 34 |

(Run 3's loading period: 1,045, 708, 201, 38, 22. The periods are not the same scene.)

Copy stage by site, per present:

| Site | Calls | Slots asked | Slots read | Changed | ms |
|---|---:|---:|---:|---:|---:|
| `desc_heap` | 39 | 23,742 | 23,469 | 204 | 207 |
| `root_srv` | 22,512 | 46,026 | 10,846 | 127 | 106 |
| `tex_refresh` | 263 | 11,159 | 11,158 | 0 | 105 |
| `desc_buffer` | 27,983 | 929,982 | 10,203 | 40 | 90 |
| `indirect` | 31,315 | 31,315 | 182 | 0 | 2.9 |
| `vb_bind`, `ib_bind` | 156 | 288 | 70 | 2.8 | 0.6 |

- The big root view is an SRV, as the dry replay said: `root_cbv` and `root_uav` do not appear.
- The stage reads a slot once per submission, and there are about 39 submissions a present: the 608-slot descriptor
  heap is read 39 times a present. In the intro there were 2 submissions a present.
- The texture refresh read 11,158 slots a present and found none changed; its budget is per submission.
- Next: whether a slot read earlier in the same present may be served without a second read. Not measured: how
  often a re-read within a present finds a change.

## Live run 8 (`30eb38a`, 2026-11-29 12:44 to 12:47; counters only, no switch set)

Ended by Claude at about 2.3 minutes (machine memory 25 of 31 GiB); kernel log 0 lines; no crash. Two read-only
agents were reading code during the run. Log `poc/runlive8-tessera-*.log`. One run; the periods are not the same
scene as run 7's.

| Period | Draws a present | Wall | Copy stage | Descriptors | Record | Fence |
|---|---:|---:|---:|---:|---:|---:|
| Run 7, 961 | 12,976 | 1,172 | 514 | 396 | 64 | 34 |
| Run 8, 1141 | 13,251 | 637 | 330 | 56 | 57 | 34 |
| Run 8, 1201 | 3,924 | 236 | 120 | 16 | 21 | 11 |

- Descriptor time fell from 396 to 56 ms a present at a like draw count (the compare skip and the cheaper order of
  `30eb38a`); of the 56, the Vulkan writes are 46.
- Texture refresh: 276 slots and 1.4 ms a present (11,158 and 105 in run 7).

Copy stage by site in period 1141, per present, with the new re-read counters:

| Site | Slots read | ms | Of those, re-reads within the present | Re-reads that found a change |
|---|---:|---:|---:|---:|
| `desc_heap` | 22,439 | 169 | 21,831 | 167 |
| `root_srv` | 10,882 | 98 | 4,283 | 0.03 |
| `desc_buffer` | 9,349 | 58 | 1,203 | 0.5 |
| `tex_refresh` | 276 | 1.4 | 207 | 0 |

- Once per present is NOT safe for the descriptor heap: 167 slots a present change between submissions of the same
  present. It is safe within measurement for `root_srv` and `desc_buffer`, and would save their re-reads: about 39 %
  of `root_srv` (about 38 ms) and 13 % of `desc_buffer`.
- What remains after that is first reads: about 6,600 slots of the root SRV a present, and the heap 37 times. Neither
  goes away by reading less often; it needs knowing what was written (the heap) or not copying at all (shared pages).
