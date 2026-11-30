# 23. The loading assert at +0x4ffd879

Labels: **measured** (a command run here, or the log), **read-in-code** (source, or `objdump -d` of the title image, read-only, nothing
run, no bytes or listings copied), **guess**. The `mcp__rea__*` tools were tried and are unavailable (no Ghidra or Hopper
configured); all disassembly is `objdump -d -M intel`. Offsets are image offsets (image base 0x140000000).

## What the arena is

- Read-in-code: the object the function at +0x4ffd520 walks is a title-side table of **texture memory pieces**, not a D3D12.X
  object. Entry = 8 bytes: start page in 4 KiB units (bits 30-51), a 4-bit kind (bits 26-29), a 12-bit id (bits 52-63).
  The id has the width of the title's resource index: the caller at +0x43c4850 indexes a global per-resource table with
  `handle & 0xfff`, stride 0x38 bytes. Entry extent = next entry's start page minus this start page.
- Read-in-code: the caller at +0x43c4850 takes a resource handle and a subresource selector, reads the page count of each
  mip (16-bit words at offset 0x18 and up of the 0x38-byte record, counted in 4 KiB pages, shifted left by 12) and hands the
  range to the virtual method at offset 0x228 (+0x28c9730), which calls +0x4ffd520. So the 0x4000 of the assert is **one mip of
  one texture, 4 pages, from the title's own per-texture table**, being copied into texture memory.
- Read-in-code: the assert: for an entry with kind != 0, the piece still to copy must be at least the whole entry (extent).
  Here it was 0x4000 against an extent 0x10000 (kind 7). A kind 0 entry may be cut freely.
- Read-in-code: the function at +0x144dab9b0-ish (title helper reading `dword & 0x1c000000 == 0x10000000`) and the resource
  record both test the same 3-bit field of the title's own texture descriptor words: the kind in the arena is the same class
  of value as the layout class held in the per-resource table. What kind 7 names exactly: not established.
- Not established (unmeasured): which function inserts the entries. A search of the image for the obvious bit-packing
  constants found the arena reader only; the writer builds entries in a way those patterns do not show. No xrefs tool was
  available. The extent of an entry therefore could not be traced to its source by reading alone.

## Decision between the candidates

- (c) the title's own streaming with no outside input: not excluded, but the old layer ran the same code to gameplay with
  different inputs, so some input differs.
- (b) XMem: the 3,427 MB request is cut in 64 KiB blocks by the title (the lookup helper at +0x4ffd920 maps an address to a
  64 KiB block index of two global ranges). Nothing in the shim or HLE differs from the old tree here (`xmem.rs` unchanged,
  research 20). No difference found.
- (a) D3D12.X answer: **found a difference** (next section). It is the only candidate with a difference between the layers.

## The difference (read-in-code, both sources read)

Old layer `victory-gpu/src/resource.rs::footprint` (the answer of `GetResourceAllocationInfo*` and the size of every created
texture): textures take their **console layout** from `victory_formats::texture::Texture` (size and alignment; the swizzle mode
from the description's layout field `0x100 | mode`, or by use when 0). Its own comment: "The title keeps these sizes in its
texture tables, and its streaming asserts when they disagree with the streamed layout", and "4 KiB for 4 KiB modes, where PC
says 64 KiB".

Shim `resources.rs::allocation` (before this change): textures took a **linear footprint** (256-byte row pitch, 512-aligned
subresources) rounded up to **64 KiB** (`align(bytes, 64 KiB)`), the code carrying `// shortcut: texture sizes use linear
footprints. Console swizzle ... can require different sizes.`

- Measured (unit test added, this session): a 64x64 RGBA8 texture, layout 0, no flags: the console layout gives size 0x4000
  and alignment 0x1000; the replaced formula gave 0x10000 (64 KiB), which is the pair in the assert (0x10000 extent, 0x4000
  to do). Both numbers come out of the same description class: a small texture in a 4 KiB mode.
- Guess (the link in the chain that is not shown): the title takes the extent of an arena entry from the size/placement the
  device gave it (`GetResourceAllocationInfo*`, creation, placement offsets), and takes the page counts of its mip table from
  the console layout it computes itself (XG). Then every small texture answers 64 KiB to the entry and 16 KiB to the stream,
  which is the assert. This was not proven: the writer of the entries was not found.
- Why the first 61 s did not hit it (guess): the first screen uses few textures. The assert appears once loading begins.

What would prove the guess wrong: the third boot asserts again at the same address with the 4 KiB-class lines showing
console sizes equal to what the title asked (see below), and an asserted entry unrelated to textures.

## Differential against the old layer, other items

| Item | Can reach the arena entry? |
|---|---|
| No-op memory notices (`memory_notices`) | read-in-code: no; the assert reads only the title's tables. |
| `port_descriptors::on()` false | no, descriptor side. |
| Empty shader/pipeline cache, `precompile` errors | no; they change pipelines, not memory layout. |
| Adapter memory 10 GiB / 3.5 GiB | same numbers as old `dxgi.rs` (research 20). |
| Null backend completes every submission at once | Guess: could matter if the title reads back a GPU-written value (a streaming feedback buffer) and picks pages from it. Not found by reading; the readback buffers were not identified. Logging of the backend boundary is owned by another agent. |
| Placed resources: offset alignment check against `info.alignment` | Changed with this fix (4 KiB class now allowed to place at 4 KiB offsets, as the old layer). |
| Buffer sizes | same formula (width, 64 KiB). |

## Changes

All in `crates/tessera-shim` (backend.rs untouched) and `Cargo.lock` (one dependency line).

- `resources.rs`: `ResourceDesc::allocation` now answers as the old layer's `footprint` did: console layout (size, alignment =
  max(asked, layout alignment)) for textures the layout library knows; else the old fallback (packed chain, 64 KiB size,
  alignment 64 KiB or 4 MiB for multisampled). `console_layout` and `chain_length` are copies of the old `texture_layout` and
  `mip_count`. `copyable_footprints` is unchanged (still the shim's own formula).
- `Cargo.toml`: `victory-formats` dependency (the crate the HLE `xg` already uses). `Cargo.lock` edited by hand to match.
- Logging, first 40 each, one line: `tessera-shim: texture size: dim .. WxHxD mips fmt samples layout flags asked-align ->
  size align` for every texture answer (every `GetResourceAllocationInfo*` entry and every committed, placed and addressed
  creation), and `tessera-shim: texture size, 4 KiB class: ...` for each answer whose alignment is below 64 KiB. XMem
  requests: the HLE already logs "title memory asked for as protection ..., kind ..., flags ..." (not changed: not my files).
- Tests: `size_tests` (4 KiB-mode texture keeps 0x4000 / 0x1000; buffer 64 KiB). 44 pass.

## Build and test results (measured, this session)

- `cargo test -p tessera-shim --locked --offline`: 44 passed.
- `cargo clippy -p tessera-shim -p victory-gpu --all-targets --offline --locked`: clean.
- `sh tools/build-windows.sh victory`: finished. `sh tools/policy-check.sh`: `policy: clean`.

## What the third boot will show

1. Lines `texture size, 4 KiB class` with size 0x4000 and align 0x1000 (or similar) before the assert: the title is now told the
   console sizes. If the assert is gone and loading goes on: the guess holds.
2. If the assert persists with those lines present: the entry's extent is not from the device answer. Then compare the
   assert's registers (kind 7, extent 0x10000) with the `texture size` lines. A texture of 64 KiB console size whose first mip
   is 16 KiB means a pool-class entry of the title's own; candidate (c) or XMem (b) (read the `title memory asked for` lines
   near it).
3. If a `texture size` line shows a format or layout with no console layout (fallback 64 KiB, align 64 KiB) for small
   textures: the layout library lacks that format; that line names it.
4. A `resource has no size` or `E_INVALIDARG` line: the console-layout path refused a description the old linear formula
   accepted (the old layer accepted the same).
