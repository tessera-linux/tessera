# 53. Architecture review, GPU time, exposure plan and picture method (2026-11-29 night)

This file holds the read-only agents' findings on tessera itself (research/52 has the forks). Labels:
**measured**, **sourced**, **guess**; `[checked]` means Claude re-read the cited line.

## 1. Architecture verdict: as built, the renderer cannot reach 30 fps

**Sourced** [checked]:
- `Engine` holds `Rc` and `RefCell`, so it is single-threaded (`live.rs:4`).
- `async_stage: false` (`live.rs:142`), and no shim code sets `LIVE_ASYNC_STAGE`. The only references are
  in `tessera-proto/src/native.rs:499` and `tessera-native/src/lib.rs:582`.
- So the title is blocked in `Live::submit` until `vkQueueSubmit`. The title and the renderer take turns,
  and the copy stage is the only reason they must.
- Every submission is fence-waited (`submit.rs:611`). About 39 a present.
- Every state-changing barrier is one global barrier (`lists.rs:22-24`, a `// shortcut:`).
- Every submission ends with an ALL_COMMANDS barrier (`submit.rs:546-556`).

**GPU gate, measured:** the replay's 64-68 ms caps the frame near 15 fps even with zero CPU cost
(arithmetic).

**Elsewhere (sourced):**
- xmem translates on 10 threads while the title records (`list/thin.rs:1-28`) and has one ordered submit
  thread (`queue/behind.rs`).
- nativ64's shaders read a registry index from the slot and index bindless arrays, with no CPU heap mirror
  (`nativ64/docs/shaders.md:994-1006`).

### Target architecture
- The title returns at Execute.
- 4-6 translate workers. Each has its own command pool and reads only `Arc` state, never title memory.
- One submit thread on a timeline semaphore.
- One completion thread: it lands read-backs, applies bottom-of-pipe writes, sets fences and retires
  objects.
- One copy of memory: the shared pool.
- Descriptors resolved in the shader from shim tokens.

### Migration
Each step goes behind a switch and is judged by wall ms at matched draws, repeated once.

| Step | Change | Targets (live27) | Wrong if |
|---|---|---|---|
| 1 | Shared pool on (after its black world is fixed) | up to 146 ms copy stage | wall falls < 80 ms |
| 2 | Release at Execute, timeline semaphore, completion thread, versioned per-flight state including the descriptor buffer | 56 ms fence | GPU busy % does not rise, or the wait moves to the present (run O) |
| 3 | A host descriptor blob built once per token at `DefineView` | 83 ms descriptors | descriptors stay > 20 ms at > 90 % hits |
| 4 | Parallel translation, `Engine` split into `Send` parts | 37 ms record | critical-path record > 15 ms |
| 5 | Descriptor lookup in the shader (seam: `VIEW_ADDRESSES`, `SLOT_STRIDES`, `descriptors.rs:57,364-369`) | rest of descriptor sync | replay GPU time rises more than CPU falls |
| 6 | Precise barriers, no per-submission ALL_COMMANDS barrier | part of GPU time | replay falls < 10 ms |

**To throw away rather than tune:**
- the copy stage and its tuning: hashing, skip predictions, `STAGE_PER`, `reach`/`descread`/`reachstat`,
  the deferred slots;
- the synchronous stage ack;
- fence-per-submission;
- single-version GPU state.

Keep the translator logic and drop the `Rc` engine's ownership model.

## 2. GPU time of the replayed frame

**Measured** from `<work>/tessera-data/`:
- **gpu busy by memory class:** class S 64-70 ms; class V 52.8 ms (`r28-classv.txt:77` [checked]).
- **descriptor buffers in video memory:** no gain (r29 68.3 ms).
- **texture views off:** 44.9 ms (`t4-notex.txt:77` [checked]).
- **breakdown mode:** adds about 7 ms of span, so per-segment numbers are upper bounds.

| Class | compute | graphics | clamp | outside segments |
|---|---:|---:|---:|---:|
| S | 46.2 | 12.2 | 7.4 | 6.3 |
| V | 35.4 | 10.5 | 6.5 | 6.3 |

- **Where the compute time is:** a few heavy dispatches. The ten slowest segments take 18.4 ms (S); one
  submission (pipelines c73a and c760, 28,800 groups) takes 8 ms.
- **Live never uses class V.** `TESSERA_LIVE_CLASS_V` exists (`live.rs:117-123` [checked]) and no launcher
  sets it.
- **Still in system memory under V:** the t255/t254/u253 system buffers (`descriptors.rs:241-243`), the
  clamp scratch (`indirect.rs:329-333`) and the primitive ring (`primitive.rs:110`).
- **Shader and compression facts** (sourced):
  - c766 and c9d1 spill 112 and 114 SGPRs (r32);
  - c73a and c761 run at wave64, where the console runs wave32;
  - every image is `MUTABLE_FORMAT` with no format list, in GENERAL (`objects.rs:588`). Guess: RADV
    turns compression off for them. Check: `RADV_DEBUG=img`.
- **Not measured:** research/18's warm repeat runs (`TESSERA_REPEAT_FRAME`) were never made. The 64-68 ms
  may overstate a running game.

**Plan:**
0. A warm repeat run (card, on the user's word).
1. Class V by default.
2. Read the ISA of c760, c9d1 and c766; `set_host_rdna(true)`; an A/B with `RADV_PERFTEST=cswave32`.
3. Narrower clamp and title barriers.
4. GPU-only host buffers to device-local.
5. Image format lists.

## 3. Black lit surfaces: the strongest lead (guess, two parts)

1. **The tiled-lighting indirect rectangle draws are dropped:** 257 a present (measured, research/52 §5).
   - To fix: a rectangle geometry stage after the translated vertex shader, with the right-angle rule of
     upstream `8ff7913` (nativ64 `rect.rs`).
   - The CPU expansion rule in `primitive.rs:133-136` is wrong for v0 right angles as well.
2. **The material depth twin is missing.** A UAV on a depth image is refused (`objects.rs:584`), so the
   draws' EQUAL depth test fails everywhere (upstream `98c654b`, `13bbd6f`; both are in an earlier private VIctory tree).

Both are needed. With only (1), the picture can stay black and still not refute it.

**Synthesis (guess):** an unlit world gives a near-zero average luminance. That gives the 0.000001 floor,
then extreme exposure, then flashes. This could unify the black surfaces, the floor and perhaps the pool's
black world.

**Wrong if:** after both fixes the luminance pass's input targets are non-dark and the floor remains.

The exposure planner's live25 analysis supports "consequence, not cause". It used awk over presents ≥ 960:
- a floor `rb=` matches a dark present 242/301 at lag 0, against 77/300 at lag 1;
- 16 dark presents had a non-floor `rb=`;
- 20 bright ones had a floor `rb=`.

## 4. Exposure: what the known defects can and cannot do

**Ruled out for the strobe** (sourced, plus the live25 log):
- failed Executes: 0 in live25;
- the 64 KiB and 256-range caps: the exposure ranges are 80 and 16 bytes (`lists.rs:2932-2934`), about
  32-36 landings a present, `readback_capped=0` in presents 1021-1080;
- the missing `note_renderer_write`: it only affects the seen table;
- coherence: it does not depend on parity;
- descriptors: "same name" on both parities (r50).

**New, sourced:**
- `stage_run` copies a whole 64 KiB title slot over the GPU page when its hash changes (`world.rs:907-918`
  [checked]). Shader UAV writes are never noted.
- In the trace, one parity's carried-over UAVs (16 and 32 bytes) share slot `0xe18a60000` with a buffer the
  title writes; the other parity's input sits alone (r50).
- Guess: a title write to that slot reverts GPU-only state on one parity.

**Planned switch:** `TESSERA_LIVE_EXPO=<first>:<last>`. It is not built; the steps are from the planner.
- Tagged read-back ranges.
- Per range, the GPU image, mirror page and title bytes.
- Small UAVs watched in `buffer_descriptor`.
- Restage-over-GPU recorded in `stage_run`.
- One `tessera-expo:` line per present.
- CPU tests.

Launch: `RUN=live29 MAX_PRESENTS=1300 PRESENT_EVERY=60 TESSERA_LIVE_READBACK=1 TESSERA_LIVE_EXPO=1020:1060 TESSERA_LIVE_PRESENT_TRACE=1`.

## 5. Picture method (planner)

- **Two fault classes.** Translation faults, which the trace can reach. Live-state faults, which no trace
  holds: the old recorder omits GPU writes.
- **`content_line` loses floats.** It counts distinct RGBA8 values after `to_rgba8` (`submit.rs:883-905`
  [checked]), so 1e-6 and 0 print the same. That is why live28's `4b0000ff` said nothing.

**Phases:**
- **P0.** Float statistics (min, max, mean, NaN), plus a pass key from the console shader hash. No run.
- **P1.** Invariants, plus research/26's three-frame card run.
- **P2.** `TESSERA_LIVE_TEE`: the renderer writes what it executed, staged and landed into a trace, so a
  live black frame can be replayed offline.
- **P3.** A paired old-tree reference with `VICTORY_CAPTURE_FRAMES`, on the user's word.
- **P4.** A first-bad-pass tool.

**Option:** a `// shortcut:` fixed-exposure switch. The performance goal allows play without lighting, and the switch would
make the pool's world measurable before the exposure fault is solved.

## 6. What paces a present, live27 presents 961-1020 (13,544 draws, 58 Executes)

Measured from `poc/runlive27-tessera-205922.log`. The `tessera-cost:` line at 961 gives wall 20,261 ms per 60
presents (337.7 a present) [checked]. The shim's `frame ledger: presents=1020` line covers the same window
[checked].

**Renderer thread:**
- Busy 335.1 ms, idle 2.6 ms.
- copy 145.9, desc 83.4, fence 55.6, record 37.4.
- picture 4.3, submit 2.5, post 2.2, scan 2.1.
- Unaccounted 0.5.

**Title's presenting thread:**
- Frame 337.6 ms.
- in Execute 274.9 ms (58.1 calls). That is our scan + record + copy + desc + bind + submit = 271.8.
- Signal 57.6 ms, which is our fence + post.
- Present 4.8 ms.
- Its own work is about 0 ms: **the title waits on the renderer the whole frame.**
- CopyPageMappings 22.9 ms on another thread, 18.6 ms of it waiting for the lock.

**Read:**
- The steps are serial by construction (sourced, `submit.rs:338-611`): one fence, a query-pool reset and
  a command-pool reset after each wait. The GPU is idle during the 272 ms of CPU work, and the CPU is idle
  during the 55.6 ms the GPU runs.
- Across live24, 26, 27 and 28, copy + desc + record is 19.7-20.1 ms per 1,000 draws. That is why live27's
  8.7 ms record cut was lost in the spread.
- The live26 profile was `cycles:u`. It saw neither `process_vm_readv`'s kernel time nor the fence sleep.

**Cheapest first:**
1. `TESSERA_DESC_ENSURE_DEDUP=1` (built, `descriptors.rs:846-859`).
   - Up to about 45-60 ms (guess: live23 measured 66 % of calls repeat within a sync).
   - Wrong if `ensure_skipped` reaches about 85k a present while `desc_buffer` falls by less than 10 ms.
2. A ring of 2-3 fences and pools, instead of a wait after every submit.
   - Upper bound 55.6 ms.
   - Differs from ruled-out B3, which overlapped the title rather than our own CPU with the GPU.
   - Risk: about 8 slots a submission that the earlier submission still reads; their writes must wait for
     its fence.
   - Wrong if the wall falls by less than 20 ms while idle stays at about 2.5.
3. **One counter:** print `gpu_ms`, the sum of `rep.gpu_total_ns` already in `acc.gpu_ns`. It splits the
   fence into GPU execution and 58 round-trip latencies. The fence stays about 50 ms at both 8k and 13.5k
   draws (live24, 27, 28).

## 7. The pool's black world is NOT the live25 pattern (measured)

**Agent's pixel statistics over existing PNGs:**
- **World, presents 930-1199:** livepool runs are dark on *both* buffers (0.000-0.011 on `…40d` and
  `…40e`). live25 alternated (`…40d` 0.005-0.010, `…40e` 0.23-0.44).
- **Intro:** both pool runs have black runs of 15-18 presents at about 203-217, 419-433 and 635-649. live24,
  25 and 28 have none.
  - livepool2 `present-000420.png` is all zero; live24's is a full picture.
  - `tessera-planes:` shows unreadable=0.
  - A 1024×1024 texture with layout 0x10a is requested just before the black at 632.
- **The same between pool and non-pool:** world draw, dispatch and drop counts (13,667 / 1,907 / 15,420
  against 13,665 / 1,869 / 15,420).
- **Different:** compute `pipeline_unresolved` in the first world period, 4,795 and 4,622 on the pool
  against 33-44 off it (`lists.rs:1811`).
- **livepool2's world PNGs at 960 and 1140** are 99.5 % exact-zero pixels, sky included.

**Ranked:**
1. The title is released at submit and nothing snapshots pool pages (`submit.rs:604`). research/48's
   "release at the fence for shared batches" is not built. This fits black in the intro and on both
   buffers.
2. Unbounded landing in shared mode (`readback_ok` false).
3. Coherence. Class S does not require coherent memory. Weakly contradicted: knowledge/03 §3.2 measured
   cached system memory coherent, in one run.
4. Lost binds, ruled out by livepool2.

**No-game checks:**
- (a) Log the pool's chosen memory-type flags.
- (b) Look in live24's log for the 0x10a texture request at the shifted presents.

**The first pool run after that:** release the title at the fence in shared mode.

## 8. Dry replay: what writes the alternating 16-byte lux buffers (measured, Claude, 2026-11-29 ~23:55)

Command: research/50's command A with `TESSERA_DRY_FLOW_NODES=9540,19105,23.20,54.12`. The output went to
`<work>/tessera-data/r52-lux-writer.txt` (931 lines, exit 0). It ran on the CPU only.

**Result:**
- `1e4` (`0xe1883fff0+0x10`) and `1e5` (`0xe18a6ff50+0x10`) are written as **buffer UAVs by a dispatch**,
  each with "no GPU writer" earlier in the trace.
- `1e9` (`0xe18a6ff70+0x10`) and `1f0` (`0xe18a6ff80+0x20`) are UAVs carried over from the earlier frame.

**Read:**
- These results exist only on the GPU. `TESSERA_LIVE_READBACK` lands copies, never UAV writes, so live25's
  `rb=` was not this buffer.
- `1e5`, `1e9` and `1f0` share the 64 KiB slot `0xe18a60000`. Any title write in that slot makes
  `stage_run` copy the whole slot back over all three (`world.rs:907-918`). `1e4`'s slot does not hold the
  carried-over pair.
- Guess: this is the parity-dependent mechanism. Test it with `TESSERA_LIVE_EXPO` (§4).
