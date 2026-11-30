# 19. First boot on the shim

Labels: **measured** (a command or the log), **read-in-code** (source or disassembly read, nothing run),
**guess**. One run is one sample.

## What the first boot showed

Source: the game log `runtb1-tessera-193021.log` (outside the tree; ANSI colours stripped with `sed`).

- Measured: the title booted on the shim with the counting null backend. The log has "device created"
  (`version=0x20004 layout=newer backend=counting-null`), the frame interval line, xmem allocations,
  DirectStorage queues, and the two boot-time precompiled-pipeline load slots logged as not written.
- Measured: the first Present came 0.507 s after device creation, with 2 executes, 2 recordings,
  0 draws and 0 dispatches.
- Measured: 0.012 s after that line the HLE logged a title memory request (protection 0x2004,
  kind 0x203000, flags 0x283, 28 MB, last `0x127400000+0x1c20000`), then a breakpoint exception
  0x80000003 at image offset +0x1c745ed with `rax = rcx = rbp = 0x80070057`. The title wrote a crash dump
  and exited.

## The cause

**Read-in-code (disassembly of the title image with `objdump -d`, read-only; no bytes copied):**

- The int3 at image +0x1c745ed is the failure branch of `if (hr < 0)` after an indirect call
  `[device_vtable + 0x70](device, &desc, &iid, &out)` at +0x1c7453f (`test ebp,ebp; js ...`).
  `ebp` is the call's result. Offset 0x70 is `CreateDescriptorHeap` in the shim's table
  (`definitions::descriptor_heap`, installed at 0x70).
- The description passed is a 16-byte constant copied to the title's stack: kind 0 (CBV/SRV/UAV),
  count 0xc38, flags 0, nodes 1 (read from the image's data at +0x1ca3fb0 and the `vmovaps` that
  copies it). The function reserves `sub rsp,0x38` and writes only those 16 bytes at `[rsp+0x20]`.
  The next 16 bytes (`[rsp+0x30]`, a pad slot, and `[rsp+0x38]`, the saved `rbx`) are not written by it.
- The shim, for a Device11 (`context.newer`), read a placement pair (address, size) from the 16 bytes after
  the description. If the address was nonzero it returned `E_INVALIDARG` when `p.size < heap size`
  (here 3128 * 32 = 100096 bytes).
- The old graphics layer (`<clones>/<private-tree>/crates/victory-gpu/src/descriptor.rs`, `create_heap`) read
  the same pair as a hint and used it only when `placement.size == size`; otherwise the heap was not placed.
  The title ran with that rule.

So the first failing call is `CreateDescriptorHeap`, and the cause is that the shim treated stack garbage
after a plain 16-byte description as a placement and rejected it. Evidence class: **read-in-code**, not
measured. What is not measured: the actual bytes at `[rsp+0x30]` and `[rsp+0x38]` in that run. The shim
returned `E_INVALIDARG` without logging, so the log cannot confirm which of the 69 `E_INVALIDARG` returns
fired. The 0x1c20000-byte (28 MB) request before the assert is **not explained**; the function at +0x1c74600,
called just before, is the likely place of an allocation (**guess**), and the next run's new lines will show whether
anything else fails.

## What was changed

All in `crates/tessera-shim` and `vendor/victory-gpu-facade`.

1. `diag.rs`: `invalid!()` / `failed!(hr, ...)` log one line for each of the first 20 failures at each
   site (key: method path and source line), then count only (`diag::REJECTED`). A line carries the Rust path of
   the method, the line, the HRESULT, time since device creation, thread index, and the arguments the site
   names. Always on, no feature gate.
2. Every `E_INVALIDARG` return in `definitions`, `device`, `dxgi`, `list`, `object`, `pipelines`,
   `queue`, `resources` and `root` now goes through `invalid!()` (67 sites). `validate` logs `E_NOINTERFACE`
   with the interface index and the IID. The two allocation failures in `definitions::Memory` log
   `E_OUTOFMEMORY` with size and alignment.
3. Detail lines at the resource sites: heap size and flags, the full resource description (dimension, width,
   height, depth/array, mips, format, samples, layout, alignment, flags) when no size can be computed,
   placed-resource offset, alignment, size and heap size.
4. `descriptor_heap`: a placement is accepted only when `address != 0` and `size == heap size`, as the old layer
   did (`// shortcut:` comment in code). If the address is nonzero but not a placement, one line logs the pair,
   so the next run shows what the title leaves there. A real placement of another size would be treated as none.
5. Accepted as the old layer accepted (`// shortcut:` comments): console formats 116, 117, 189, 191 (4 bytes),
   118-120 (3 bytes), 190 (1 byte) in `format_block`; a mip count above the chain length (old layer did not
   reject it). These were read-in-code differences, not seen failing in the log; they are guesses as to
   what the title needs.
6. Facade: `is_multiple_of` in `queue_backend.rs` and an `allow` on `create` for clippy only.
7. Tests: a plain description followed by nonzero bytes is not a placement; a rejected call logs its method and
   only the first 20 times.

## Build and test results

- `cargo test -p tessera-shim`: 41 passed (measured, this session).
- `cargo clippy -p tessera-shim --all-targets` and `-p victory-gpu --all-targets` (the facade): clean.
- `sh tools/build-windows.sh victory`: finished. `sh tools/policy-check.sh`: clean.

## What the next boot run should show

If the fix is right (the ruling-out observation is the next list):

- No `CreateDescriptorHeap ... returned 0x80070057` line; a line "the 16 bytes after the description are address ... size ..." may appear
  for each descriptor heap whose stack bytes are nonzero (that confirms the garbage reading).
- The title goes past +0x1c745ed. The first Present line and counts continue beyond the 2 executes of the
  first boot.
- The title may then fail elsewhere. Whatever it hits is now named: look for lines starting
  `tessera-shim: <method> (line N) returned 0x...`.

If the fix is wrong:

- The same assert at +0x1c745ed with a `CreateDescriptorHeap` line showing `E_INVALIDARG` from another
  branch (kind or `Memory` failure), or an assert at a different address with a log line naming another method.
- If there is no `returned 0x...` line at all before the assert, the HRESULT does not come from a shim
  method returning through `invalid!`/`failed!` (for example `E_NOTIMPL` paths, the HLE, or an `HRESULT` the shim
  computes some other way); then the call stack frames +0x1b4da15 and +0x5861b6e are the next things to read.
