# 24. The loading assert, third analysis: the list total was rounded to 64 KiB

Labels: **measured** (command or log), **read-in-code** (source of the shim, the old layer, or the title image through `objdump`,
read-only), **guess**. Trace: the old layer's `trace-1795876185.tess`, read with `tessera-trace dump --frame 0` (resource,
reservation and mapping records; nothing copied into the tree). Logs: `runtb3-tessera-195344.log`, `runtb4-tessera-195818.log`
(ANSI stripped). Offsets are image offsets.

## 1. What the trace says about the entry and the address

Entry decode (arithmetic on rbx = 0x02c002e69c0031b4): start page (bits 30-51) 0xb9a, kind (26-29) 7, id (52-63) 0x2c = 44. So
rsi 0xb9a000 is the start page times 4 KiB, a byte offset inside the arena, not a title address.

- Measured: no resource of the trace covers 0xb9a000, 0xb9a000000 or 0xb9a0000000 (49,067 CreateResource records, all
  `how` 0 (14, committed) or 2 (49,053, at an address), scanned).
- Measured: rcx 0xc5bb3c000 is covered by three resources of the trace, all created at an address (device 0x428): #5206 at
  0xc5bb34000, #5208 at 0xc5bb38000, #5216 at 0xc5bb3c000, each 4 KiB-swizzle (layout 0x105) textures with recorded size around
  0xab000 (#5216: 1024x512, format 78, 8 mips, size 0xac000). They sit **0x4000 apart**, so they overlap by size. The same 64 KiB
  page also holds #5178 (128x4, format 11, size 0x4000) at 0xc5bb30000. So four 16 KiB pieces share one 64 KiB page: the 4-page
  (0x4000) piece of the assert is one of these.
- Measured: 0xc5bb3c000 lies in a 5-page reservation at 0xc5bb00000 (`Reserve`, kind 1), mapped by `MapPages` from pool pages
  [95821, 100901, 95823, 98259, 100905]. The page 0xc5bb30000 is pool page 98259 (the 4th), neighbours are not contiguous. The
  address is **not inside any XMem allocation** the HLE logs (boot 4 log lines "title memory asked for": 0xe00000000+0x89700000
  and 0xe89700000+0x185c00000 are the nearest; the trace's page pool is at 62435360768 = 0xe89700000). It is a GPU virtual window
  the title fills with page-mapping calls (`CopyPageMappingsBatchX`, one registered pool).
- Measured: textures of this class are placed at 4 KiB-aligned addresses (e.g. #5200 at 0xc5bb71000) inside such windows.
- Measured: id 44: trace object Resource#44 is 256x128, format 61, layout 0x105, recorded size 0x8000, at 0xe00010000. Equal to a
  size answer in boot 4 (256x128 fmt 61 -> 0x8000, 0x1000). Whether the title's id 44 is this resource is **not shown** (our ids
  and the title's handle numbering are different counters).
- Not found in the trace: the arena itself (it is title memory; the trace has pages, not the title's tables).

## 2. The difference (read-in-code, old layer vs shim)

`GetResourceAllocationInfo` (0xc8), `...1` (0x2f8) and `...2` (0x360) all answer the total of resources placed one after
another. Old `resource.rs::place`: `total.size = last offset + last size`, `total.alignment = max(64 KiB, each alignment)`.
Shim `resources.rs::allocation_list` (before this change): the same, and then `total.size = align(total.size, total.alignment)`,
with the total alignment starting at 64 KiB. **For one texture of console size 0x4000 (alignment 0x1000) the old layer answered
size 0x4000 / alignment 0x10000; the shim answered size 0x10000 / alignment 0x10000.** That is the pair of the assert (extent
0x10000 in the arena, 0x4000 to copy). Research 23 changed the per-resource sizes only; this rounding was not touched, so it is
unchanged in boots 2, 3 and 4, which fits the identical values (measured: same rbx, rsi, rcx, r8, r13, r14 in all three logs).
Also measured: boot 4 shows the title asks four variants per texture (layout 0 / 0x105 times asked alignment 0 / 0x1000), all
answering the per-resource size, e.g. 0x8000 / 0x1000 for 256x128 format 61.

Status: **read-in-code difference, found; that it causes the assert is not proven.** Chain assumed (guess): the title builds its
arena entries from the totals `GetResourceAllocationInfo*` gave and its mip page counts from its own layout. What would prove it
wrong: boot 5 asserts at the same address with the same registers although the answers are now 0x4000 / 0x10000 (the new
"texture answer" lines show it, and the memory ring shows the info calls).

Fix (`resources.rs`): `allocation_list` no longer rounds the total. A unit test pins 0x4000 / 0x10000 for one 64x64 RGBA8 texture
and offsets 0 / 0x4000 for two (`size_tests`, 45 tests pass).

## 3. Every answer through which the title learns a size, alignment or address

| Answer | Old layer | Shim | Verdict |
|---|---|---|---|
| Per-texture size and alignment (`footprint` / `allocation`) | console layout, alignment max(asked, layout), size rounded to it | same (copied in research 23) | same |
| Fallback for formats the layout library lacks | packed chain, 64 KiB, 4 MiB multisampled, pow-2 check on alignment | same, no pow-2 check on the fallback alignment (committed memory then fails); format table differs for 66, 107-109 (shim sizes them, old refuses) | different, obscure; not reached by the 80 logged answers |
| `GetResourceAllocationInfo` 0xc8 / 0x360 totals | no rounding of the total | rounded to the total alignment (64 KiB) | **different, fixed now** |
| `GetResourceAllocationInfo1` 0x2f8 | not filled | filled (same code as 0x360) | not in the old layer; census says the title does not call it |
| Failure answer (unknown size) | size u64::MAX, alignment 0, `each` entry all-ones for the failing one | size u64::MAX, alignment 0; `each` entries after the failure not written | nearly same |
| `GetCopyableFootprints` 0x130 / 0x380 | block-rounded width and height, depth/stencil planes with 512 pitch, planes indexed by subresource | width and height not rounded to blocks, no plane split, 256 pitch | different (read-in-code); the total can differ for block formats with 2x2 and 1x1 mips and depth formats; not shown to reach the arena |
| Resource `GetDesc` 0x50 | saved description | saved description | same |
| `GetGPUVirtualAddress` 0x58 | data address (checked to 40 bits for diagnostics) | committed: the memory's address; placed: heap address + offset; at-address: the given address | same, no 40-bit check in the shim |
| Heap `GetDesc` 0x40, heap address | saved description; heap alignment max(asked, 64 KiB) | saved description (alignment as asked, 0 becomes 64 KiB for the memory only) | same value returned; memory alignment differs only for asked < 64 KiB |
| `CreatePlacedResource` 0xe8 offset rule | offset multiple of the resource alignment, end within heap | same | same |
| `CreatePlacedResourceX1` 0x428 (at address) | address non-zero, no size check | same, plus an overflow check | same |
| Unimplemented resource and residency handlers | no implementation reached | diagnostics log a call to an unimplemented handler | boot 4 logged only the two deserialize methods |
| `RegisterPagePoolX` 0x250 / `Unregister` 0x258 | 64 KiB-aligned address, handle = index + 1 | same | same |
| `CopyPageMappingsBatchX` 0xf8 | maps through the host's mappers, S_OK; E_INVALIDARG when no mapper is set | validates kinds and ranges (E_INVALIDARG on a bad run), records, maps through the mappers | different in validation only: a run the old layer accepted and the shim refuses would show as `returned 0x80070057` |
| Texture streaming pool | the inspected implementation uses the named registration and mapping paths above | same paths | no separate texture-streaming interface was exercised in boot 4 |
| XG layout queries | HLE `xg.rs` with `victory-formats` | the same file (vendored unchanged) | same |

Slots filled by something that is **not** `missing` (so neither logged nor counted) and are not real: read-in-code in `slots.rs`
(`object.rs` `stubs!`): every generated stub calls `missing` first, including those returning 0 (u32/u64) or null; there is no
silent generated default. Hand-written no-ops: `ignore_filter` (`SetDebugErrorFilterX`, S_OK), `ignore_callback`
(`SetAllocatorCallbackX`, void), `resources::unmap` (void), `set_validation_flags` and `validation_flags` (stored only),
`placement_desc` and `get_desc1` (the saved description; no mip region), `matching_identifier` goes through `missing` and returns 1.
All six are the old layer's choices.

## 4. Diagnostics added for boot 5

- `texture answer:` one line for every **distinct** (dimension, size, mips, format, samples, layout, flags, asked alignment,
  quality) with its (size, alignment); at most 2,000 lines; ` FALLBACK (no console layout ...)` when the library gave no layout.
  Replaces the first-40 lines.
- At a breakpoint, after the existing report: `last 64 memory calls`, oldest first: `CreateHeap`, `CreateResource` (how, description,
  heap offset, address, size, alignment) and each `GetResourceAllocationInfo*` call (count, first description, the answer).
- `not a 64 KiB multiple: <what> <value> (no. n)`, first 200, for placed offsets, at-address resource addresses, heap addresses,
  page-mapping destinations and pool addresses; the memory report header prints the total. Measured in the trace: at-address
  textures of the 4 KiB class are legitimately 4 KiB-aligned, so these lines will appear for them; the count is what is read.

## 5. What boot 5 decides

1. Assert gone, loading continues: the rounding was the cause (measured then).
2. Same assert, same registers: the answers of the info calls are not the entry's source. Read the memory ring: the last info calls
   before it name the sizes the title was given; the 4 variants per texture and the total should now be 0x4000 / 0x10000 for a
   16 KiB texture. Then the remaining candidates are, in this order: (a) `GetCopyableFootprints` differences (row pitch, block
   rounding); (b) the page-mapping calls (a pool page mapped as a whole 64 KiB where the title expects four 16 KiB pieces: look at
   the "not a 64 KiB multiple" lines and the first page mapping calls); (c) the title's own tables built from pack files (the
   coordinator's note: same values in three runs, 3 s after the pack files open; fixed data cannot be excluded).
3. `FALLBACK` lines: a description the layout library does not know; its sizes are the packed formula.
4. An assert at another address: the new report's ring names what was last asked.

## Build and test (measured, this session)

- `cargo test -p tessera-shim --locked --offline`: 45 passed.
- `cargo clippy -p tessera-shim -p victory-gpu --all-targets --offline --locked`: clean.
- `sh tools/build-windows.sh victory`: finished. `sh tools/policy-check.sh`: `policy: clean`.
- Files: `crates/tessera-shim/src/{resources.rs, diag.rs, queue.rs}`.
