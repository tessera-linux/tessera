# 20. Second boot on the shim

Labels: **measured** (a command or the log), **read-in-code** (source or disassembly read with `objdump -d`, read-only,
nothing run, no bytes copied), **guess**. One run is one sample. Log: `runtb2-tessera-193548.log` (outside the tree;
ANSI colours stripped).

## What the second boot showed

- Measured: the first fix held. The title ran 61 s at 30.0 Presents a second (presents=1560, executes=3120,
  signals=3119, recordings=7655, draws=29615, dispatches=1502, write_failures=0).
- Measured: `unfilled_calls=28139` was already 28139 at presents=60 (3.15 s after device creation) and did not change
  up to presents=1560. All of it was counted in the first seconds, none during the 60 s of steady running.
- Measured: after the user pressed Enter the HLE logged DirectStorage "file opened" lines for pack files, then a
  breakpoint exception 0x80000003 (the title's own assert) at image +0x4ffd879. No `returned 0x...` line from the shim's
  refusal logging appears in the log.

## 1. What the assert checks

**Read-in-code.** The `int3` at +0x4ffd879 is the failure branch of a function that starts at +0x4ffd520
(called from +0x28c9730, which is called through a virtual method at offset 0x228 of a title class from +0x19421b0,
which is called from +0x43c4850). Everything in that chain is code of the title:

- The function walks a sorted array of 8-byte entries held in an object it is given (array pointer at +0x20, count at
  +0x28; the object is picked by a one-byte index out of a global table). Each entry packs a 22-bit start page (bits
  30-51), a 4-bit kind (bits 26-29), a 12-bit field (bits 52-63) and other bits. The extent of an entry is the distance to
  the next entry's start page. The function is given a range (an address and a size) and cuts it into one piece per
  entry it touches; for each piece it fills a small stack record and makes an indirect call through
  `[object+0x18]`'s table, offset 0x18, with that record as the only argument.
- The assert: when the entry's kind field is nonzero and the size still to do is smaller than the entry's extent, the
  title stops. The registers say: kind 7 (`rbx & 0x3c000000 = 0x1c000000`), extent `r8 = 0x10000` (64 KiB), size to do
  `r14 = 0x4000` (16 KiB), entry start `rsi = 0xb9a000`. So **the title wrote or copied 16 KiB into the start of a 64 KiB
  entry whose kind is not zero, and that kind requires the whole entry to be covered.** (read-in-code from the
  registers in the log and the code; the meaning of kind 7 is not known.)
- `rdx = 0x1c000000` in the task's register list is not a size: it is `rbx & 0x3c000000` (the kind bits) at the moment of
  the assert, and `r13 = 0x4000` is the smaller of the two sizes. `rcx = 0xc5bb3c000` is the address (base plus offset)
  the title passed in.
- The size `0x4000` comes from a title table (`word[table + class*2 + 0x20] << 12`, 4 pages) in the caller at +0x43c4850.
  It is not an output of any D3D12.X call there (read-in-code).

**Is it a D3D12.X vtable call or a result from our objects?** Read-in-code, no.

- The only indirect call in the failing function goes through offset 0x18 of an object it holds at `[context+0x18]`.
  Offset 0x18 is `GetPrivateData` (4 arguments, `this` included) on a D3D12 object: slot 3, after the three IUnknown methods,
  as in the desktop `ID3D12Object` and in `object::table`. The title calls it with one argument (the record), so the callee is a title class, not one of ours.
- The same context object has `[context+0x30]->Release` and `[context+0x18]->[0x40]` in its destructor, and the virtual
  method at 0x228 sits in a title vtable (the title's own class, a singleton registered at start-up). Nothing in this
  chain calls XMem*, VirtualAlloc or DirectStorage.
- The first test on the entry (the address lookup, the helper at +0x4ffd8c0) compares the address with two global ranges
  and a table of 64 KiB blocks: the title's own bookkeeping of a memory arena in 64 KiB blocks. The entries therefore
  come from the title's own tables, filled by code that the log does not show.

**What is not known (unmeasured):** which call fills the entry with kind 7, and whether anything we returned
(an allocation size or alignment, a heap or resource address, an XMem result) is what makes the 16 KiB piece land in a
64 KiB kind-7 entry. No run measured it. The three candidates a next run can separate:

1. A D3D12.X answer: `GetResourceAllocationInfo` (size 16 KiB where the console says 64 KiB), a heap or resource
   address, a heap size. Check: log those answers (below).
2. An XMem answer (HLE, `xmem.rs`, unchanged from the old tree): size or alignment of the 3,427 MB request
   (protection 0x2404, kind 0x42000, flags 0x23, logged at 53.7 s) that the title then cuts into 64 KiB blocks.
3. The title's own decision (a streaming path that only exists after Enter). The old tree reached gameplay, so this
   path ran there, with other inputs.

## 2. The unfilled calls

**Measured:** the log has exactly two "is not written" lines, `ID3D12Device11::slot_67 at offset
0x218` and `slot_57 at offset 0x1c8` (the two pipeline-deserialize slots, under the shim's slot labels).

**Read-in-code:** every path that adds to `diag::UNFILLED_CALLS` is `object::missing`, and `missing` writes one
"not written" line the first time each (interface, slot) is called. The generated list and queue stubs and the explicit
`missing` calls (`marker`, `end_event`, `matching_identifier`, `sampler2`, the sampler border table, `unknown_pipeline`)
all go through it. So every unfilled call that happened belongs to one of the two logged slots: **28139 calls in total
to the two pipeline-deserialize slots, split between them unknown** (the counter was one number). Both return
`E_NOTIMPL` and write a null object. The counter is not counting anything else (read: `object.rs`
`missing`, `diag.rs`; the generated list stubs also call `missing`).

The old tree answered both slots the same way (`E_NOTIMPL`, null out; `device.rs` `unknown_pipeline` there, whose comment
says the title "goes without that pipeline, silently"), and it reached gameplay. So these calls are the same as in the
run that worked and are not, by this evidence, what stops the title (guess for the claim that they are harmless later:
the old tree did not show a failure from them).

The 84,000 pipeline definitions of research 15 and 28139 calls: the first number is a different count (definitions
recorded by the old layer). Not reconciled.

### Per-slot counts, now visible

Added in `diag.rs`: a count per (interface, slot) in the newer layout's numbering, incremented in `object::missing`. A
report of the 20 most called slots (count, interface, method, byte offset) is written:

- at the stall guard (inside `stall_report`),
- every 600 Presents (`tessera-shim: unfilled calls (present N): total ..., top ...:`),
- when the title raises a breakpoint (a vectored exception handler, first in the chain, writes the stall-style report,
  with the call ring, for the first two breakpoints and passes the exception on),
- at C-runtime exit (`atexit`; written only if the process ends through it, which `ExitProcess` from the HLE may not do).

## 3. Comparison with the old layer and the change

No difference was found that would explain the assert, so **no fix is made**. Compared (read-in-code):

- Committed resource memory: from the title's allocator with the same attributes in both layers. Heap memory (`CreateHeap`):
  both use our own `alloc_zeroed` with 64 KiB alignment.
- `GetResourceAllocationInfo`: both place resources one after another with 64 KiB total alignment; not compared
  formula by formula (the shim's `allocation_list` and the old `place`).
- Adapter memory: old `dxgi.rs` reports the console model's split (GPU-optimal as dedicated video, standard as shared);
  the shim reports the same two numbers (`hooks::title_memory`, 10 GiB and 3.5 GiB). Same.
- Facade stubs (`title_memory_*`, `kernel_writing`, page-window helpers): they are no-ops for the title's views of its
  own memory. This run produced no evidence for or against the assumption in research 16 that nothing reads their
  effects; the assert does not read any host-side state (read-in-code: the failing function reads only the title's tables).

Changed (all in `crates/tessera-shim`): `diag.rs` (per-slot counts, `unfilled_report`, report at every 600 Presents,
at the stall, at a title breakpoint and at exit), `object.rs` (`missing` counts the slot), `tests.rs` (the per-slot count
sees an unfilled call). Test added in `diag.rs`: counts, order, out-of-range ignored, report format.

## Build and test results

- `cargo test -p tessera-shim --locked --offline`: 42 passed (measured, this session).
- `cargo clippy -p tessera-shim -p victory-gpu --all-targets --offline --locked`: clean.
- `sh tools/build-windows.sh victory`: finished (the Windows-only exception handler compiled).
- `sh tools/policy-check.sh`: `policy: clean`.

## What the third boot should show

If the assert is the same one (same address, the same registers):

- The new lines before it: the breakpoint report with the top 20 unfilled slots and the last 32 calls. If the top
  list still holds only the two pipeline-deserialize slots, the unfilled slots are not involved (consistent with this note).
  If the list has gained other slots, the title reached code that the first 61 s did not, and the new slots are the
  suspects.
- To separate the three candidates above, the next step is to log the answers of `GetResourceAllocationInfo*`,
  `CreateHeap` and placed-resource creation (size, alignment, address) at the time of the breakpoint. Not added in this
  step: the assert's inputs were not shown to come from them, and logging every call of them would be large.

If the assert is at another address or the title runs on: the new report names the slots called in that period.

What would show this note is wrong: a `returned 0x...` line from a D3D12.X method just before the breakpoint (then the
failure is a refusal after all), or a count of an unfilled slot that rises right before the breakpoint.
