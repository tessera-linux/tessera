# 43. The indirect clamp's cost and how to cut it (2026-11-29, read-only study)

Labels: **measured** (output file and line), **code** (file:line), **guess**. A study by an agent; the two code
claims marked * were re-read by Claude. Nothing was built or run for it.

## Facts

- **Measured** (`tessera-data/r31-breakdown-v.txt`, frame 1, class V, breakdown mode): the clamp is 1,739 segments,
  6.467 ms of 53.9; 6,693 commands, about 3.85 a batch; outside segments 6.347 ms. The clamp's own barriers and the
  render-pass split are outside its segments, so its real cost is higher than 6.5 ms.
- **Code***: `hoist` (`lists.rs` 2046) runs at the start of every decode batch and after every call where
  `writes_memory` (`lists.rs` 1992) is true. That is every `Dispatch`, `DispatchX`, copy, bottom-of-pipe write
  and indirect dispatch, whatever range it writes. Each non-empty hoist adds a global barrier, one or more
  dispatches, a global barrier and `end_rendering` (`lists.rs` 664-671, 2110-2130).
- **Code**: the written sets `WrittenSet` and `objects.uav_buffers` (`indirect.rs` 218, `objects.rs` 437) exist per
  submission but `hoist` does not use them. `gpu_args` (`lists.rs` 2032) tests the argument range only, not the
  count word.
- **Guess**: the batch count follows the direct dispatches that have indirect consumers right after them (1,739
  batches against 1,837 dispatches); not matched record by record.

## Options, ranked

1. **(b) One clamp batch at the start of a submission** for every indirect command whose argument AND count ranges
   lie outside both written sets. Saving: guess, the largest. Risk of a device loss: low (nothing in the submission
   can write those ranges). Wrong if: `ring full` / `table full` drops appear, or a count word overlaps a written
   range. First add a counter of batches by category (outside the sets / inside) to size it.
2. **(d) Narrower barriers** (compute write to indirect read instead of ALL_COMMANDS) and no pass split when no pass
   is open. Saving unmeasured, risk low. Wrong if outside-segment time does not fall.
3. **(a) Merge neighbouring batches** across a writer that cannot alias: needs per-dispatch write sets, which
   bindless descriptors hide. Small saving, higher risk.
4. **(c) Skip the clamp for bounded writers**: needs shader analysis that does not exist; the original device
   loss came from GPU-written arguments. Not recommended.

Control for any change: `TESSERA_CLAMP_BATCH=0` (`lists.rs` 2049).

## Live path

**Code**: the live path builds the same `Engine` (`live.rs` 495) and the same hoist, so the cost and cut (b)
apply there too. Live waits for each submission's fence (`live.rs` 17); with (b), CPU writes between submissions
must be staged before the clamp reads them. Priority: this is GPU time, and the live game is CPU-bound today
(live20: 442 ms a present, MangoHud GPU 16 %), so the cut waits behind the CPU work.
