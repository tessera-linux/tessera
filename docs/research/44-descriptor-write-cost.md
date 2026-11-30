# 44. The live descriptor writes cost half of a world present (2026-11-29, read-only study)

Labels: **measured** (live20 log, `poc/runlive20-tessera-183141.log`, world period at present 1,021, 60 presents,
26,498.6 ms wall), **code** (file:line), **guess**. A study by an agent; nothing was built or run for it.

## The cost

- **Measured**: `desc_write_ms=4520.4` (75 ms a present) for `desc_writes=7,473,296`. Separately, the copy stage's
  `desc_buffer` site: 7,142,008 calls, 63,128,898 slots asked, 1,220,394 read, 6,800 changed, 8,784.8 ms (146 ms a
  present). `desc_write_ms` excludes the nested copy-stage time (**code** `periodic.rs` 181-195), so the two add:
  about 13,300 ms of the 26,499, half the wall.
- **Measured**: 95.6 % of the host writes are buffer descriptors (7.14M stage calls against 7.47M writes).
- **Code**: per buffer descriptor, `buffer_descriptor` (`descriptors.rs` 771-805) calls `world.ensure_range`
  (`world.rs` 1221): the copy stage for the range, `note_gpu_range` (a per-slot bit loop), `pool.ensure_bound`,
  then `vkGetDescriptorEXT`. No cache maps (type, address, range, format) to descriptor bytes. Image views are
  cached per `ViewKey` (`objects.rs` 273-289) and are not the cost (guess, from at most about 331k image writes).

## Why so many slots change

- **Code**: "changed" (`descread.rs` 122-169) compares the first 12 bytes of each 32-byte slot with a per-heap
  shadow. With the bounded read, a part not read for several syncs is compared with an old shadow, so "changed"
  means "different from the last compare of this part".
- **Measured**: of 11.9M changed slots, 7.47M became writes; the other 4.43M were not view records (the heap holds
  free-list links and, from slot 163,840, buffer data; **code** `descriptors.rs` 371-376).
- **Not resolved**: the stage saw 3,628 changed 64 KiB parts (at most 7.4M slots if each counted once) against
  11.9M changed slots: parts count again across syncs, or the shadow lags the stage.

## Options, ranked (savings are guesses)

1. **Deduplicate `ensure_range` within one sync** (skip the stage, `note_gpu_range` and `ensure_bound` for a
   pair already ensured in this sync). 63.1M slots asked against 1.22M read suggests heavy repetition. Risk low
   (same bytes staged moments earlier; 584 of 657,464 re-reads changed). Wrong if distinct (address, range) pairs
   are close to 7.14M a period.
2. **Cache `vkGetDescriptorEXT` output** by (type, address, range, format). Saves only the driver's share.
3. Bound the stage per call by range size. 4. Skip writes whose host bytes are unchanged. 5. Stop counting
   non-descriptor slots as changed. 6. Memoise `table_entry` lookups.

Next: counters that split `desc_write_ms` (driver call, `ensure_range` outside the stage, distinct pairs and keys
per sync, unchanged host bytes) and option 1 behind `TESSERA_DESC_ENSURE_DEDUP=1`, by an agent.
