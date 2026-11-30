# 36. The native side's cost per period

Built 2026-11-29 after `35-second-live-run.md`, which had 1,533 of 1,685 ms of a gameplay frame inside `Execute` with no
split, and a cumulative copy-stage figure that was read as a per-frame one. Not yet run on the card.

- Switch: `TESSERA_LIVE_COST_EVERY=<presents>` (default 60, `0` = off). Read once when the renderer starts.
- Output: one stderr line per period starting `tessera-cost:` with `key=value` fields. Every figure is a delta of the period.
  `sh tools/run-summary.sh <log>` prints two tables of them, per present.
- Code: `crates/tessera-render/src/periodic.rs` (counters, delta logic, line format, tests). The steps add to process-wide
  relaxed atomics; the copy stage and the draw counts are read from state the engine already keeps, so the copy stage has no
  new code. The line is written after the batch that contains the period's last present has finished.
- Parts of the batch (live thread, wall, disjoint): `defs`, `scan`, `record` (translation, copy stage taken out), `copy`,
  `desc` (descriptor mirror, copy stage and texture work taken out), `texconv`, `texup`, `bind`, `submit`, `fence`, `post`,
  `present`, `picture`, `retire`. `unaccounted_ms` is `batch_ms` minus their sum. `idle_ms` is the period's wall time minus
  `batch_ms` (the live thread waited for the title). Pipeline and shader figures come from worker threads and overlap.
- `copy_changed` is slots read minus slots equal to the last copy; `copy_bytes` is slots written times 64 KiB.
- Not attributed: record decoding and the `Execute` bookkeeping in `Core::process`, the `tessera-live: present` line itself,
  and any time inside a step that the step does not time (inside `record`, per-command cost is not split).
- `shader_n` counts conversions and shader-cache loads alike (the cache lookup is inside the timed step).
