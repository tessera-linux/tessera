# 46. Live 20 recording and fence costs

**Measured** from `rtk proxy grep '^tessera-cost: at_present=1021'` on `poc/runlive20-tessera-183141.log`.
One world sample, 60 presents starting at 1,021. Recording took 2,663.7 ms (44.4 ms/present), the fence
scope took 2,937.0 ms (48.95 ms/present), and wall time was 441.64 ms/present. There were 2,311 queue
Executes, 752,563 draw-class records and 106,942 dispatch records (38.52, 12,543 and 1,782 per present).
**Measured** from the same log's `tessera-live: present 1020` and `1080` summaries (`rtk proxy grep -E`),
the cumulative recordings rose from 7,069 to 20,101, about 217 per present or 5.64 per Execute.
**Code** (`live.rs:734–764`, `periodic.rs:254–259, 287–296, 360–375`, `stats.rs:236–244`) the fields are
batch-end counter deltas. `draws` counts attempts, including mesh dispatch and one per `ExecuteIndirect`,
whose arguments can produce multiple commands (`lists.rs:1858–1917`). References use current tree lines.

## What `fence_ms` covers

**Code** (`submit.rs:590–613`) yes, chiefly wall time the renderer CPU spends waiting for its Vulkan
submission to complete. The scope starts after queue submit and acknowledgment, wraps `vkWaitForFences`,
and includes advancing `done_sub` and reclaiming plane buffers. It can include the sparse-bind semaphore
delay and host wakeup delay. The GPU timestamp pair is a separate measurement (`submit.rs:537–555, 620–650`).
Texture upload, submit, post-fence query readout and fence reset, command-buffer cleanup, and
present/readback are outside this scope (`submit.rs:501–527, 599–629, 667–688`, `live.rs:966–973, 1193–1207`).

**Code** (`live.rs:329–349, 573–593, 626–628, 781–793, 866–889`, `submit.rs:597–612`) the acknowledgment
already lets the title proceed after queue submit, before the fence. The renderer calls `execute_words`
inline and waits before it can process the next Execute or take another batch. The next batch can queue
during the wait. GPU completion still gates published progress, which backs title fences (`live.rs:17–20`).
**Code** (`submit.rs:355–362, 537, 622–629, 667–685`, `descriptors.rs:280–297, 392`, `world.rs:691, 1342`,
`indirect.rs:353–359`, `primitive.rs:115–117`) the next Execute reuses mutable state. Safe overlap starts with
decoding owned recording words and requesting pipelines. Recording and staging ahead also need per-flight
query/command resources, clamp and rewrite scratch, versions of mutable descriptors and staged bytes or
proven disjoint ranges, plus ordered retirement, present/readback and title-visible completion. Explicit
queue signals/waits and list memory waits are currently ignored (`live.rs:908`, `lists.rs:913–915`).

## What `record_ms` covers

**Code** (`submit.rs:331–410, 412–486`, `periodic.rs:188–216`) this is translation wall time less the nested
copy-stage, texture-conversion and upload counters. The earlier pipeline scan, later heap mirror, bind flush
and submit are separately timed. `lists.rs:475–537` also tracks decode and translation thread CPU time for replay.

| Frequency | Code and work |
|---|---|
| Per Execute | `submit.rs:347–410` sets up timestamp and indirect state and gathers list stats, heaps, descriptor reach and targets. The queue record and tag lookup are outside the scope (`live.rs:854–886`). |
| Per recording | `lists.rs:412–476, 532–538` allocates one primary command buffer, begins/ends it, sets up translator state and closes rendering. Timestamp wrapper buffers are charged to submit (`submit.rs:529–565, 603`). |
| Per list call | `lists.rs:476–520, 736–809, 895–938` decodes, tallies and dispatches each opcode, including setters, clears, copies, barriers and ignored calls. Indirect lookahead also runs at decode batch starts and after potential writers (`lists.rs:1992–2007, 2046–2099`). |
| Per draw/dispatch | `lists.rs:858–905, 1226–1266, 1270–1383, 1803–1917` checks limits and resolves the pipeline, then prepares rendering and bindings and emits draw/dispatch commands. Binds and push rebuilds are conditional. `push` resolves root addresses and gathers heap reach before comparing the new constant block with the old one (`lists.rs:1530–1685`). Rewrites and indirect expansion can add work. |

**Measured** arithmetic gives 1.15 ms of mixed recording work per Execute. The period provides no timing
split between list setup, all-opcode handling and draw preparation (**code** `periodic.rs:330–337`).

## Ranked cuts

**Guess** ranges below are ms/present for this workload and are non-additive. With one Execute ahead,
each wait can hide at most the prep that's ready and safe to do during that wait. Compare critical-path
wall time and matched output, with draws, dispatches, issued/dropped work and indirect work held comparable.

| Rank | Change | Guessed saving | Observation that would rule it out |
|---|---|---:|---|
| Fence 1 | Pipeline CPU prep for the next Execute while this one runs. Start with decode/scan, then use two completion-tracked slots for safe recording/staging. | 15–35 ms wall with slots | Paired submit/ready/fence timestamps show under 15 ms of eligible prep fits the waits per present, or the same delay moves to backpressure, upload or present. |
| Fence 2 | Batch clamp work where both argument and count ranges are proven stable, and narrow its barriers (`lists.rs:2071–2132`, [43](43-clamp-cost.md)). | 2–8 ms fence | Clamp dispatches and pass splits fall at equal indirect work, but GPU timestamp and fence sums fall by under 2 ms. |
| Fence 3 | Coalesce adjacent compatible Executes with stable inputs and no required intermediate completion, preserving order and each Execute's budget. | 1–4 ms fence | Few adjacent Executes qualify, or fewer submits leave wait sums within 1 ms once queue gaps and GPU time are accounted for. |
| Record 1 | Avoid repeated pipeline/attachment lookup and root-state rebuild for unchanged inputs. Invalidate on pipeline, heap, mapping or descriptor content changes as required. | 6–15 ms record | Sampled prepare/push time or valid cache hits are too small, or fewer rebuilds save under 6 ms with identical bindings and reach. |
| Record 2 | Decode once for pipeline discovery and translation, and reuse indirect lookahead decisions where valid. | 2–6 ms record | At equal records and indirect work, the exclusive record timer saves under 2 ms, or scan plus record stays flat because decode moved to `scan_ms`. |
| Record 3 | Reuse a bounded set of command buffers per command pool after completion. Measure allocation/begin/end apart from post-fence free/reset. | 1–4 ms record | Allocation timing is under 1 ms/present, or reuse saves under 1 ms or brings back memory growth (`submit.rs:667–675`). |

**Measured** in the old renderer (run O, `docs/knowledge/02-ruled-out.md:48`), async submit reduced time in
submit calls from 197 to 1.6 ms while the wait moved to present and median frame time went from 321 to 316 ms.
