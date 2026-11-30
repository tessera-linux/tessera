# 14. The GPU timer, the batched indirect clamp, texture accounting (2026-11-28)

Labels: **measured** (command named), **read-in-code** (file), **sourced** (URL), **guess**.
Status: code written, built, clippy and policy clean, `TESSERA_DRY=1` run once (exit 0, zero amdgpu fault lines). **No GPU run of the new code
has been made**: the initial verification used dry replay only. The later GPU timings appear below.

## 1. Cause of the wrong timer: a readback bug on the CPU side

**Read-in-code, ash 0.38.0 `src/device.rs:2059`:** `get_query_pool_results::<T>` passes `query_count = data.len()` and `stride = size_of::<T>()`.
`submit.rs` called it with `T = u64` and a buffer of `2 * n_queries` words plus `WITH_AVAILABILITY`. Stride 8 bytes means query k writes its value
at word k and its availability at word k+1, and query k+1 then overwrites that word with its own value. Consequences, all matching
`tessera-data/runC-3.txt` ("ts raw" lines, **measured** earlier):

- The raw print `i: res[2*i]` showed the value of query `2*i`. Printed "1:" was query 2 (the first-draw stamp), which is why "query 1" read 3 to 30
  microseconds after query 0 and earlier than the "recording" stamps (those were queries 4, 6, 8 ...).
- The `ok(i)` test read `res[2*i+1]`, the value of query `2*i+1`, so recordings looked "unavailable" whenever an odd slot was unwritten.
- The slots reading available with values 0 and 1 are the trailing availability words, not values.
- It also asked the driver for `2 * n` queries of a 1,024 slot pool (valid only because n was at most 32).

Fix (read-in-code, `submit.rs`): results are read as `[[u64; 2]; QUERIES]`, stride 16. Not yet confirmed on the card (pending run 1).
Not the cause: recorded vs host reset, ALL_COMMANDS vs BOTTOM_OF_PIPE, the first-draw mark (called for direct draws, dispatches, mesh
dispatches and indirect commands; `had_draw` is set there, `lists.rs first_draw_mark`), and the pool is not touched by the clamp or uploader
(grep of `query`/`timestamp` over `crates/` finds only `submit.rs`, `lists.rs` and a pool test).

## 2. Do end-of-pipe stamps wait for compute on this hardware

**Sourced, Mesa 26.2.5 (`pacman -Q mesa` gives 1:26.2.5-1; vulkaninfo driverInfo "Mesa 26.2.5-arch1.1"), file
`src/amd/vulkan/radv_query.c` of tag mesa-26.2.5 at gitlab.freedesktop.org/mesa/mesa:**

- `radv_write_timestamp` (line 2722): TOP_OF_PIPE is a CP copy of the clock; every other stage is `radv_cs_emit_write_event_eop(BOTTOM_OF_PIPE_TS ...)`.
- `radv_CmdWriteTimestamp2` (line 2739) adds `PS_PARTIAL_FLUSH | CS_PARTIAL_FLUSH` before the write only when
  `instance->drirc.debug.flush_before_timestamp_write` is set. **Measured:** `/usr/share/drirc.d/00-radv-defaults.conf:41` sets
  `radv_flush_before_timestamp_write` only inside the `^UnrealEngine` engine block; no `~/.drirc`; so it is off for this process.
- **Guess (not measured):** with the option off, a BOTTOM_OF_PIPE stamp is an end-of-pipe event that waits for graphics work but not for compute
  waves, so a stamp after compute-only work can read early. The source shows the option exists for this; no experiment here shows the early read.
- `radv_stage_flush` (`radv_cmd_buffer.c:7611`, same tag): a barrier whose source stage includes COMPUTE_SHADER, BOTTOM_OF_PIPE or ALL_COMMANDS sets
  `CS_PARTIAL_FLUSH`, and ALL_COMMANDS also `PS_PARTIAL_FLUSH`. `radv_CmdWriteTimestamp2` calls `radv_emit_cache_flush` before writing, so a barrier
  recorded just before the stamp is applied first.

Change: the end stamp (query 1, last command buffer) is preceded by an ALL_COMMANDS to ALL_COMMANDS memory barrier. The start stamp needs none (the
previous submission was waited for). The per-recording end stamps are removed: they were unreliable and the last one is replaced by query 1.
Query 2 (before the first title draw) stays a plain BOTTOM_OF_PIPE stamp; it only starts the "title" figure (first draw to end).

## 3. What the figures mean now

- Per submission: `gpu total = stamp1 - stamp0` (valid for every submission; the end cb is always submitted). Includes whatever the title work did
  plus the renderer's own clamp dispatches and barriers; the sparse-bind semaphore wait is before stamp 0.
- **gpu busy** = sum of `gpu total` over submissions. **span** = first start stamp to last end stamp (includes the CPU gaps between submissions, since
  the replay waits for each submission and translates the next one in between).
- **fence wall** = wall time from `vkQueueSubmit` returning to the fence signalling, per submission, summed ("fence wall sum"). Independent of timestamps.
  Expected gap fence wall minus gpu total: queue wake-up and fence latency per submission, the sparse bind wait and anything the GPU does before stamp 0
  and after stamp 1. Pending: measure and explain with the three runs.
- A submission without both stamps prints `n/a` and is excluded from busy and counted as "untimed".

## 4. Batched indirect clamp (Problem 2)

Before (**measured**, `tessera-data/runC-3.txt` and research/12): 113 passes without indirect, 5,111 passes and 14,531 barriers with the per-command clamp.
After: pending (the replay prints "N render passes", "barriers" and a new line "indirect clamp: B batches carrying C commands, S single clamps, D dispatches").

Design (read-in-code, `lists.rs hoist`, `indirect.rs`, `shaders/indirect_clamp.comp`):

- The shader now takes a table of 48-byte entries (one per `ExecuteIndirect`); workgroup x is the entry, y the 64-record chunk. Entries with at most 64
  records go in one dispatch; each larger one gets its own dispatch. SPIR-V regenerated with glslang and checked with `spirv-val --target-env vulkan1.3`
  (measured: "valid").
- `hoist` runs at the start of every decode batch of a list (1,024 records) and after every "writer" (dispatch, copy, memory write, indirect dispatch). It scans
  forward to the next writer, collects the `ExecuteIndirect` records that take the GPU path, emits one barrier, the clamp dispatches and one barrier, and
  keeps each bounded copy for its command (`planned`, keyed by the record's sequence number in the list). The command later finds its copy and only binds and
  draws. A command with no prepared copy (table full, ring full, record outside the stretch) takes the old per-command path (`stats.clamp_single`).
- Scratch ring: the batch never wraps (`take_nowrap`); a wrap happens only when no prepared copy is waiting and after the barrier.
- // shortcut: draws and mesh dispatches are not treated as writers, so a pixel or mesh shader writing the argument buffer of a later indirect command in
  the same stretch is not seen. In frame 1 all 6,332 argument ranges lie in UAV buffers (research/12 section 1.1) and are written by compute in this
  design (**guess**, not checked). `TESSERA_CLAMP_BATCH=0` restores the per-command clamp: one run with it can compare the "indirect GPU clamp:" counts
  (looked at, emptied, shortened) against the batched run; they should be equal.
- `TESSERA_INDIRECT=raw` (no clamp at all; the GPU reads the title's bytes; counted indirect draws use the `*_indirect_count` calls; counted indirect
  dispatches are not issued): refuses with exit 2 unless `TESSERA_FORCE=1`. **Not run.**

## 5. Texture accounting (Problem 3)

Read-in-code: `TexBudget::charge` (`descriptors.rs`) charges `reach::host_bytes` once per (address, format, width, height) and skips render and depth
targets (flags & 3), while `Objects::make_image` makes an image per resource object and takes the driver's size. So the printed budget excludes render
and depth targets, and counts repeats of one key once. Which part explains "3 GiB budget, 6.05 GiB handed out" is **not yet measured**: the replay now prints
a line "image memory by class (driver size / budget estimate)" with textures, repeats of an earlier key, render targets, depth targets, bytes handed out and the
size of the driver blocks. Pending run 1. After it, the charge or the printed wording is to be corrected to what the line shows.

## 6. Numbers

Pending: three timed runs of frame 1 (`TESSERA_TS_RAW=1` on the first), per-submission table, CPU by stage, passes and barriers after batching, and the
bias statement. The bias, from the code (not from a run): the figure includes the clamp dispatches and barriers, texture uploads are outside the timed
submissions (separate flush, `uploader.flush`), pipeline waits are CPU-side and outside; it lacks every dropped draw and dispatch (research/12 section 5),
textures refused over the budget (their slots are null descriptors) and null heap slots, so it understates the real work unless the dropped work is small.

## 6. Numbers (coordinator's card runs, 2026-11-28 about 19:25)

Command: `TESSERA_TEXTURE_BUDGET_GIB=3 target/release/tessera-replay <run-3 trace> --frame1`; outputs
`tessera-data/t1.txt`, `t2.txt`, `t3.txt`, and `t4-notex.txt` (`TESSERA_NO_TEXTURE_VIEWS=1`). Every run exit 0,
zero amdgpu fault lines in the kernel log.

- The readback fix is confirmed: all 23 submissions have a start and an end stamp in every run.
- Frame 1, gpu busy (sum of the 23 per-submission spans): **65.8, 69.9, 64.3 ms** in three runs; fence wall
  sum 86.1 and 88.9 ms in the first two (it includes 14 ms in submission 2, which waits for sparse binds).
- Without texture views: 44.9 ms (one run).
- Batching: 167 render passes and 4,623 barriers (was 5,111 and 14,531 per command; 113 passes with indirect
  off); 1,739 clamp dispatches carry the 6,693 commands.
- Largest submissions (t1 / t2 / t3, ms): 19: 23.0 / 26.4 / 22.1; 22: 10.2 / 10.3 / 10.3; 11: 7.2 / 7.6 / 7.3;
  12: 6.2 / 6.3 / 5.9; 15: 5.7 / 5.4 / 5.3.
- Image memory by class (driver size): textures 2.94 GiB, render targets 2.39 GiB, depth 0.72 GiB: the budget
  covers textures only, which is the "6.05 GiB against 3 GiB" of earlier runs.

What this figure is and is not. It is the card's elapsed time for frame 1 as the replay issues it, each
submission timed alone with the card idle between them (the replay spends about 8 to 15 ms of CPU between
submissions, and seconds before the first). Unmeasured and able to raise it: the card's clock state after
idling; the 1,739 clamp dispatches; pipelines compiled during the frame. Unmeasured and able to lower it:
24,620 textures refused over the budget read as null; no finished lit image is produced, so some passes work
on empty input; 5 dropped draws; sample masks not applied. So it is one reading with unknown net bias, not the
title's frame time on this card.
