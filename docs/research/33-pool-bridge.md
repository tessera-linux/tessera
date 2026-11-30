# 33. The pool bridge: xmem notices to pool overlays (step A, Windows side, 2026-11-29)

Labels: **read** = read in code (file:line), **measured** = a command was run (named), **guess** = reasoning, not observed.
Nothing here was run in the title or on the card. Specification: note 31 (section 3.2 table, 3.5, "Step A"); the ABI is note 32;
the open questions are note 34.

## 1. What was built

| Piece | Where |
|---|---|
| `pool_bridge` module: `PoolBackend` trait, `Bridge` (reservation record, (section, index) to pool page, view records, counters), global entry points, `NotWired` and `LinkBackend` | `vendor/victory-gpu-facade/src/pool_bridge.rs`, tests in `pool_bridge/tests.rs` |
| Calls from the notice functions, next to the existing `tessera_shim::hooks::title_memory_changed` | `vendor/victory-gpu-facade/src/memory_notices.rs` |
| The pool's unix entries as calls (`INIT` ABI 4, `POOL_CREATE`, `POOL_ALLOC`, `POOL_FREE`, `POOL_MAP_BATCH`, `POOL_FORGET_RANGES`, `POOL_STATS`) | `crates/tessera-shim/src/pool_link.rs`, `unix.rs` (`load_dispatch`) |
| Ledger category "pool bridge" (all threads, presenting thread), status-line hook | `crates/tessera-shim/src/ledger.rs`, `hooks.rs`, `diag.rs` |
| `POOL_XMEM=1` in the boot launcher; the counters in `tools/run-summary.sh` | `tools/run-tessera-boot.sh`, `tools/run-summary.sh` |

`vendor/victory-hle` was not edited.

**Reservation record.** `tessera-pool` links Vulkan (`ash`) and calls `libc::mmap` (`crates/tessera-pool/src/lib.rs:727-790`
**read**), so it is not a dependency of the Windows-side facade. `extents.rs` has no dependencies. The facade includes that one
file by `#[path = "../../../crates/tessera-pool/src/extents.rs"]` (`pool_bridge.rs`, top). One source, no copy. Whether the whole
`tessera-pool` crate would build for Windows was NOT tried.

**Off by default.** `TESSERA_POOL_XMEM=1` turns it on. Every hooked notice does `if pool_bridge::enabled()`, one relaxed
atomic load once decided (first call reads the environment). With it off the `Remapping` guard stays a flag and does nothing,
the ledger prints no "pool bridge" key, and the presents line is the old line (the hook returns an empty string). Cost of the
check **not measured**.

## 2. Notice orders relied on (read in `vendor/victory-hle/src/modules/xmem.rs` unless named)

| Notice | Order the HLE gives | Bridge action |
|---|---|---|
| reservation | `title_memory_allocated` :172 (when not a 64 KiB placeholder), then `title_memory_placeholder` :175 (placeholder, no commit). A 0x42000 reservation (:176-181 comment) sends both | `allocated`: reserve as Committed, or commit if inside a reservation. `placeholder`: reserve as Placeholder; or, when `allocated` just recorded exactly that extent, release and re-reserve as Placeholder; inside a bigger reservation it must already be a placeholder (else `placeholder_mismatch`) |
| commit over a placeholder | `title_memory_replacing_placeholder` :129, then the call, then `title_memory_allocated` :172 | commit comes from `allocated`. **Deviation from note 31's table**, which has `replacing_placeholder` do the commit: `show` also calls it before every view (:1746), so it cannot say which it is. It is only counted |
| section | `title_memory_section` :680 after `CreateFileMapping`; `title_memory_section_gone` :491 in `Section::drop` | allocate / free a pool run, page `i` = `first + i`. Gone with views still overlaid: forget them first, then free (the pool refuses to free mapped pages, note 32) |
| view (`map`, :1713-1730) | `show`: `replacing_placeholder` :1746, `MapViewOfFile3`, `title_view_shown` :1782; back in `map`: `title_memory_remapped` :1723, `title_memory_view` :1725 | the view notice comes after Wine's mapping exists: Wine's bytes are readable then. Overlay |
| view (`change`, :1535-1612) | per op `title_memory_unmapping` :1548 (the old view), system calls on worker threads, then per op `title_memory_remapped` :1577, `title_memory_view` :1578, or `title_memory_placeholder` :1582 | the views are applied in ONE batch (see 3) |
| unmap (:1848-1895) | `title_memory_splitting` :1875 (only when the view reaches past the range), `title_memory_unmapping` :1877, `UnmapViewOfFile2`, `title_memory_placeholder` :1889, then `map` of the parts that stay | forget on `unmapping` (before the call). `splitting` is counted only: the unmapping of the WHOLE view follows and carries the forget |
| `VirtualFree` (:1992-1998) | `title_memory_freed(at, size)` before the call, not for preserve/coalesce | `size` 0: release the recorded extent, forget its views. `size` > 0: decommit (the notice does not carry the call's kind, so the partial release of a placeholder is read as a decommit and counted `freed_with_size`; the record then keeps the range as Reserved) |
| mapping change | `title_memory_remapping()` guard held across `unmap` + `map` (:1215, :1299, :1352, :1390) | the guard is the batch window (3) |

## 3. Batching and the unmapped-views rule

While a thread holds the `Remapping` guard its view notices are queued (thread-local) and applied as one `POOL_MAP_BATCH` when the
outermost guard drops. Any other notice on that thread applies the queue first, so order is kept. A view notice outside any guard is
applied at once. **Between the notice and the guard's end the title thread that made the mapping call is inside the HLE; other threads
can read the Wine view (same bytes). A write by another thread in the window between the bridge's read of Wine's page and the overlay
is lost (guess: the title does not touch a page it is remapping). The checksum check counts the part of that window it can see
(`mismatch_race`).**

**Prevalidation (note 32: a failed batch cannot be rolled back to Wine's bytes once `MAP_FIXED` replaced a view).** The bridge sends a view
only when its own tables pass every check the native side makes before its first mapping: address non-null and 64 KiB aligned, length and
section offset aligned, slot below 2^31, the section known with pool pages, the pages inside the section's run, the whole run inside the
mirror (`PoolBackend::mirror`; a run partly inside is refused, as the native side does; wholly outside is also refused here), the range a
placeholder in the reservation record. A failure leaves the range on Wine's view and is counted. If the native side still fails with
`MAP_FAILED` or `ROLLBACK_FAILED` (an `mmap` failure, for example `vm.max_map_count`) the failure is `destructive`: the bridge counts
`batches_destructive` and `destroyed_pages`, and writes back the pages whose bytes it had read (`restored_pages`). Pages overlaid
before are not read again and are NOT restored (the title sees zeros there): `destroyed_pages` minus `restored_pages` is the damage.

## 4. The check that can prove the approach wrong

For every page overlaid the FIRST time the bridge reads the whole page from Wine's view, checksums its first and last 64 bytes (FNV-1a,
128 bytes), reads those 128 bytes again just before the batch (a difference is `mismatch_race`: a write during staging), then after the
batch writes the page into the pool page and reads the 128 bytes back (a difference or a failed write/read is `mismatch_copy`).
`checks` counts the pages. If `mismatch_copy == checks` the likely cause is the memory kind of the overlay (note 34 section 2.3, a guess).
Pages seeded before are not compared with the pool (the pool page holds newer bytes by design). They are counted
(`reoverlay_pages`) and the two ends of Wine's view are read and compared with the last reading of that page (`reoverlay_checks`;
a difference is `section_changed`: the section's bytes changed between two overlays, by a DirectStorage page-list write (note 34
section 1) or a write through a view that was not overlaid). Only 128 of 65,536 bytes are compared: a change elsewhere in the page is
not seen (so `section_changed` is a lower bound).

## 5. Reading the counters

The periodic presents line (every 60 presents) gets ` pool_xmem=1 key=value ...` before the `;` that ends the shim's part;
`tools/run-summary.sh` prints them under "pool bridge", from the LAST such line (cumulative). Keys:

- `pool_wired` 1 when a real backend, 0 for the stub. `pool_notices` hooked notices handled.
- `pool_overlays` / `pool_overlay_pages` views and pages overlaid. `pool_overlays_failed` and `pool_failed:<reason>` views left on Wine,
  by reason: no_backend, unknown_section, not_placeholder, unaligned, beyond_section, seed_read, other, bad_argument, no_class,
  page_range, not_allocated, outside_mirror, mmap.
- `pool_bytes_on_wine` / `pool_bytes_on_pool`: bytes of the views now shown that are Wine's own / pool pages (a gauge).
- `pool_batches`, `pool_batches_failed`, `pool_batches_destructive`, `pool_destroyed_pages`, `pool_restored_pages`,
  `pool_refused_outside_mirror`.
- `pool_seeded_pages` (copied at first overlay), split `pool_seeded_zero_pages` / `pool_seeded_nonzero_pages`; `pool_checks`,
  `pool_mismatch_race`, `pool_mismatch_copy`.
- `pool_reoverlay_pages`, `pool_reoverlay_checks`, `pool_section_changed`, `pool_reoverlay_read_failed`.
- `pool_forgets`, `pool_forgotten_pages`, `pool_forgets_failed`, `pool_sections`, `pool_sections_failed`.
- `pool_unknown`: unmap, release, commit and placeholder notices that did not fit the reservation record (an unrecorded range; counts
  the title's memory calls that did not go through the console calls, note 31 defect 11, only where they are later unmapped or freed).
- Kernel writes: `pool_written_pages_calls/bytes` (`title_memory_written(.., pages = true)`, DirectStorage page lists), `pool_written_raw_*`
  (`pages = false`), `pool_kw_*` (`kernel_will_write`, default `VICTORY_STREAM_NOTICE`: raw and page writes together, after the bytes are
  there), and the `..._on_pool_*` forms for ranges that show pool pages; `pool_kernel_writes_on_pool` all kinds.
- `pool_bridge_ms`, `pool_bridge_ms_presenting`: milliseconds since the start in the bridge, summed over threads and on the presenting
  thread (includes the ledger's own clock reads). **Per frame**: the frame ledger line gains `pool_bridge` (ms per frame, all threads),
  `pool_bridge#` (calls per frame) and `present_thread:pool_bridge`; the summary lists them in the ledger tables.

`VICTORY_STREAM_NOTICE=0` is set by the launcher when `POOL_XMEM=1`. What it changes (xmem.rs:599, :956, dstorage.rs:1611-1616, **read**):
after a DirectStorage write the HLE calls `title_memory_written(at, len, pages)` instead of `kernel_will_write(at, len)`. In VIctory's GPU
layer it chose how the host copies were told; in this build the facade's notices do nothing else, so the only effect is which notice the
bridge counts. Time held in `PHYSICAL` inside the notices (note 34 item 9) is not measured.

## 6. Real backend

Wired from note 32, but not run. `LinkBackend` calls `tessera_shim::pool_link` (entries 0, 1, 6, 7, 15, 16, 17 with the blocks of
`tessera_proto::native`). The marshalling is tested against a fake dispatcher (`pool_link::tests`, `pool_bridge::tests::the_link_backend...`).
The pool's size is not decided in the notes, so there is no default: without `TESSERA_POOL_S_GIB=<GiB of class S>` the backend is the
stub, logs `backend not wired` and every range stays on Wine (all counted `no_backend`). With it, the facade loads
`tessera_native.so` (beside the executable, or `TESSERA_POOL_NATIVE=<Windows path>`), `INIT` with ABI 4, and `POOL_CREATE` with
`CREATE_SHARED_RENDERER_DEVICE`, a mirror at `0x1_0000_0000` of 2^40 bytes (note 31 section 3.1, a **guess**; a view outside it is counted
`outside_mirror`). `POOL_CREATE` creates a Vulkan device: it needs the card. Not combined with the live renderer in the same process
(two `INIT`s and two pools: untested).

## 7. Not verified

- Nothing ran in Wine or in the title. The bridge ran only against the fake pool on Linux. Whether the real library accepts these calls in
  this order, the cost per frame, the memory kind of the overlay (note 34 section 2.3) and `vm.max_map_count` behaviour are unmeasured.
- DirectStorage page-list writes miss an overlay (note 34 section 1); the bridge counts, does not repair.
- The title's `VirtualAlloc` calls outside the console calls are not noticed (note 31 defect 11).
- `ReadProcessMemory`/`WriteProcessMemory` on the pool's mapping kind (guess: may fail).
- Section pool runs live until `title_memory_section_gone`; the double count of memory (file pages plus pool pages) is note 34 section 4.
- A Windows-side compile of `tessera-pool` as a whole.
