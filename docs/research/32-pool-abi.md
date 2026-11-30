# 32. Pool ABI, version 4 (2026-11-29)

Source of truth: `crates/tessera-proto/src/native.rs` (the doc comments and the size/offset test `native::tests::blocks`).
Call convention unchanged: `__wine_unix_call_dispatcher(handle, entry, args)`, `args` points to the block, 8-byte aligned, the
return value is a status. Addresses are title addresses (the Wine process and the unix library share one address space).
Pages are 64 KiB. All blocks are `#[repr(C)]`, little endian, multiples of 8 bytes.

## Changes

- First version of this file (step A, native side). Nothing else changed after it was written.

`INIT` refuses a caller built for another version: every Windows-side caller must send `abi_version = 4`
(`native::ABI_VERSION`). Blocks of version 3 did not change in layout.

## Entries added

| Entry | No. | Block | Size |
|---|---|---|---|
| `POOL_MAP_BATCH` | 15 | `PoolMapBatchArgs` (+ array of `MapBatchEntry`) | 48 (+32 per entry) |
| `POOL_FORGET_RANGES` | 16 | `PoolForgetRangesArgs` (+ array of `ForgetRange`) | 48 (+16 per range) |
| `POOL_STATS` | 17 | `PoolStatsArgs` | 208 |

`entry::COUNT` is 18. Existing entries 0 to 14 keep their numbers (`POOL_ALLOC` 6, `POOL_FREE` 7, `POOL_UNMAP` 3, `POOL_MAP` 2,
`LIVE_INIT` 10 ... `LIVE_TARGET` 14).

There is no `POOL_OPEN_SHARED`: the single owner is chosen with flags (below).

## New flags and status

- `PoolCreateArgs.flags` (struct layout unchanged, 56 bytes): `CREATE_NO_RESIDENCY` = 1 (existing),
  `CREATE_SHARED_RENDERER_DEVICE` = 2 (pool on the renderer's own device with `MirrorOptions::recommended()`, kept in the
  library state for `LIVE_INIT`), `CREATE_SURFACE` = 4 (with 2: device made with the surface and swapchain extensions).
  Without 2 the pool is made as before (own device, eager binds). Flag 4 without flag 2 is `BAD_ARGUMENT`.
- `LiveInitArgs.flags` (layout unchanged, 120 bytes): `LIVE_USE_POOL` = 16: use the pool and device of `POOL_CREATE` with flag 2.
  `POOL_STATE` if there is none. Step A does NOT use it from the Windows side; the renderer behind it is step B (no copy stage,
  reads the mirror at title addresses) and has not run on the card.
- `status::ROLLBACK_FAILED` = 12 (see `POOL_MAP_BATCH`).
- Failure reason codes (`native::fail`): 0 NONE, 1 BAD_ARGUMENT, 2 NO_CLASS, 3 PAGE_RANGE, 4 NOT_ALLOCATED, 5 OUTSIDE_MIRROR,
  6 MMAP, 7 OTHER.

## `MapBatchEntry` (32 bytes, same as `PoolMapArgs`)

| Offset | Field | Type | Meaning |
|---|---|---|---|
| 0 | `address` | u64 | title address of the first slot, 64 KiB aligned, non-null |
| 8 | `pages` | u64 | address of `count` u32 pool page indexes (4-byte aligned), or 0 |
| 16 | `class` | u32 | 0 = S, 1 = V |
| 20 | `count` | u32 | pages, at least 1 |
| 24 | `first_page` | u32 | first page when `pages` is 0 (consecutive pages `first_page + i`) |
| 28 | `reserved` | u32 | 0 |

## `POOL_MAP_BATCH` (entry 15), `PoolMapBatchArgs` (48 bytes)

| Offset | Field | Type | Dir | Meaning |
|---|---|---|---|---|
| 0 | `entries` | u64 | in | address of the array of `MapBatchEntry` (8-byte aligned) |
| 8 | `count` | u32 | in | entries, 1 to 65,536 (`BATCH_MAX`) |
| 12 | `flags` | u32 | in | 0 |
| 16 | `pages_mapped` | u64 | out | sum of the entries' `count` on success, 0 on failure |
| 24 | `failed_entry` | u32 | out | index of the entry at fault, `0xffffffff` if none or not attributable |
| 28 | `reason` | u32 | out | `fail` code |
| 32 | `epoch` | u64 | out | pool epoch after the call |
| 40 | `elapsed_ns` | u64 | out | ns inside the pool |

Semantics:

1. Prevalidation of every entry before the first `mmap`: aligned non-null address with slots below 2^31, `count` >= 1,
   `reserved` 0, class exists, every page index inside its class and allocated, the whole run inside the mirrored range
   (a pool with a mirror; a run that is partly inside is refused) or wholly outside it. First failure: status below, nothing
   changed (no mapping, table, bind, epoch or `pages_mapped`).
2. Entries are then applied in order with `MAP_FIXED | MAP_SHARED` over the caller's address space. The later entry wins on a slot
   covered twice. The same pool page may be listed any number of times (aliases, also inside one batch). Neighbouring pages
   of one chunk share one `mmap`.
3. If an `mmap` fails (for example the kernel's `vm.max_map_count`), every slot the batch changed is put back: a slot that
   showed a pool page before is mapped to that page again; a slot that showed no pool page gets anonymous read-write memory
   (// shortcut: the bytes the caller had there were replaced by the first mapping and cannot come back). Tables, page
   slot lists and queued binds return to what they were. Status `MAP_FAILED`, reason 6. If a restoring `mmap` fails too,
   status `ROLLBACK_FAILED`.
4. Epoch rises by one on success only.

Status: `OK`; `NOT_INITIALISED`; `POOL_STATE` (no pool); `BAD_ARGUMENT` (1, 2, 3, 4, 5 above and any bad argument);
`MAP_FAILED`; `ROLLBACK_FAILED`; `FAILED` (panic).
Thread-safety: the entry takes the library's global lock (serialised with every other pool entry) then the pool's state
lock. The caller owns the address space of every entry for the call and must not touch it concurrently (as `POOL_MAP`).
A page unbound in the sparse mirror until the next flush; the batch queues the binds, it does not flush them.

## `ForgetRange` (16 bytes)

| Offset | Field | Type | Meaning |
|---|---|---|---|
| 0 | `address` | u64 | title address of the first slot, 64 KiB aligned, non-null |
| 8 | `count` | u32 | 64 KiB slots, at least 1 |
| 12 | `reserved` | u32 | 0 |

## `POOL_FORGET_RANGES` (entry 16), `PoolForgetRangesArgs` (48 bytes)

| Offset | Field | Type | Dir | Meaning |
|---|---|---|---|---|
| 0 | `ranges` | u64 | in | address of the array of `ForgetRange` (8-byte aligned) |
| 8 | `count` | u32 | in | ranges, 1 to 65,536 |
| 12 | `flags` | u32 | in | 0 |
| 16 | `slots_forgotten` | u64 | out | slots that showed a pool page and were forgotten |
| 24 | `failed_range` | u32 | out | index of the range at fault, `0xffffffff` if none |
| 28 | `reason` | u32 | out | `fail` code |
| 32 | `epoch` | u64 | out | pool epoch after the call |
| 40 | `elapsed_ns` | u64 | out | ns inside the pool |

Semantics: `UNMAP_FORGET` for each range. Slots that show a pool page are removed from the pool's tables and their sparse
unbinds are queued (inside the mirror). Slots that show nothing are skipped. **The address space is not touched** (safe
before or after Wine replaced the view). All ranges are checked first; after that the call cannot fail. Epoch rises by one
if at least one slot was forgotten. Status: `OK`, `NOT_INITIALISED`, `POOL_STATE`, `BAD_ARGUMENT`. Thread-safety as
`POOL_MAP_BATCH`. The existing `POOL_UNMAP` with `UNMAP_FORGET` keeps working (one range).

## `POOL_STATS` (entry 17), `PoolStatsArgs` (208 bytes)

Offsets: `flags` 0 (u32, in, 0), `reserved` 4 (u32, 0), then u64 outputs at 8 + 8 i in this order:

| i | Field | Meaning |
|---|---|---|
| 0 | `epoch` | rises by one for every call that changed at least one slot (`pool_map`, batch, `pool_unmap`, forget) |
| 1 | `map_batch_calls` | successful `POOL_MAP_BATCH` calls |
| 2 | `map_batch_entries` | entries applied by them |
| 3 | `pages_mapped` | pages mapped by any entry (twice mapped counts twice) |
| 4 | `mmap_calls` | `mmap` calls to map pages |
| 5 | `pages_unmapped` | slots unmapped or forgotten |
| 6 | `forget_calls` | successful `POOL_FORGET_RANGES` plus `POOL_UNMAP` with `UNMAP_FORGET` |
| 7 | `slots_forgotten` | slots forgotten by `POOL_FORGET_RANGES` |
| 8 | `map_ns` | ns inside `POOL_MAP` and `POOL_MAP_BATCH` (failed calls included) |
| 9 | `forget_ns` | ns inside forget calls |
| 10 | `shmem_bytes` | bytes of class S chunks created |
| 11 | `vram_bytes` | bytes of class V chunks created |
| 12 | `pages_allocated_s` | class S pages allocated now |
| 13 | `pages_allocated_v` | class V pages allocated now |
| 14 | `mapped_slots` | slots showing a pool page now |
| 15 | `binds_sent` | sparse bind entries sent |
| 16 | `flushes` | flushes that sent binds |
| 17 to 24 | `failures[0..8]` | failed pool calls by `fail` code; index 0 is 0 |

Status: `OK`, `NOT_INITIALISED`, `POOL_STATE`, `BAD_ARGUMENT`. Thread-safety as the other pool entries.
