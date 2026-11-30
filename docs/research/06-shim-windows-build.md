# 06. Windows shim and Wine ABI self-test

Here **sourced** refers to the named file and line. **Measured** refers to the named
command and its output. VIctory source paths below are relative to
`crates/victory-gpu/src` in an earlier private VIctory tree unless another root is named.

## Windows build

**Sourced.** `<work>/NOTES.md:69–70,1260` identifies cargo-xwin, the MSVC target
and locked diag/release builds. The command and shared cache variables reconstructed
from earlier sessions are in [research/03 §6](03-loader-hle-seams.md#6-how-the-existing-build-is-produced-on-this-machine).
A search for `cargo xwin`, `XWIN_CACHE_DIR` and `target-run57` across local launch scripts
and Markdown notes found the notes and the existing run 57 build directory. The exact
original shell command was absent from those scripts. The installed toolchain directory
contains the Windows MSVC Rust standard library.

**Measured.** From the tessera root, `sh tools/build-windows.sh` uses the following
environment for its final command. It waits for
`pgrep -f '(diag|release)/victory.exe run'` to return no matches.

```sh
work="<work>"
target=$work/target-tessera-shim
toolchain=1.98.1-x86_64-unknown-linux-gnu
export CARGO_HOME="$target/cargo"
export RUSTUP_HOME="$work/rustup"
export RUSTUP_TOOLCHAIN="$toolchain"
export XWIN_CACHE_DIR="$target/xwin-cache"
export PATH="$work/rustup/toolchains/$toolchain/bin:$work/cargo/bin:$PATH"
export CARGO_TARGET_DIR="$target"
cargo xwin build --offline --locked --target x86_64-pc-windows-msvc -p tessera-shim
```

The first attempt with only the Windows Cargo registry failed offline with
``error: no matching package named `ash` found`` while resolving the workspace.
The successful script merges copies of the installed Cargo registry and the Linux
Cargo registry into the new target. It links the existing CRT and Windows development files (and the
`DONE` marker) into a target-local xwin cache. The cargo-xwin source at
`cargo/registry/src/*/cargo-xwin-0.24.1/src/compiler/clang_cl.rs:455–476,617–630`
shows why the cache must be writable. Cargo-xwin writes CMake and compiler launcher
files there. The original toolchain and Windows development files are read in place.

The first successful compilation of both crates reported `Finished dev profile
[unoptimized + debuginfo] target(s) in 1.78s` and Bash `time` reported
`wall=2.144 s`, including the build script. The final build compiled the shim in
1.32 s with the proto crate cached and reported `wall=1.410 s`. Artifacts are under
`target-tessera-shim/x86_64-pc-windows-msvc/debug/` in `<work>` as
`tessera_shim.dll` and `libtessera_shim.rlib`. `file` identified them as an x86-64
PE32+ DLL and an ar archive. `x86_64-w64-mingw32-objdump -p tessera_shim.dll` listed
the six HLE names and `tessera_shim_dump_trace`.

## Object layouts

| Title-visible layout | VIctory source |
| --- | --- |
| The 16-byte header has a function table pointer at +0x00, the 32-bit device-index word at +0x08 and the atomic 32-bit refcount at +0x0c. The shim leaves the device-index word zero. | `object.rs:42–48` |
| The device ABI prefix is 0x58 bytes. A null constant-buffer address is at +0x10. The 16-word area starts at +0x18, with byte 0 set to 1 to select out-of-line calls. The shim keeps per-device state after the prefix so both generations can coexist. | `device.rs:103–123,151–169`. The shim's size and offsets are compile-time assertions in `src/device.rs`. |
| The allocator puts its type at +0x10. The command list also puts its type at +0x10, then the put pointer and four write limits at +0x18 through +0x38. All five 64-bit fields start at zero. | `list.rs:93–108,145–147` and the inline fallback test at `list.rs:2388–2411` |
| The list has 64 reserved words, then 128 graphics and 128 compute root-header words. Its 32-byte pipeline shadow occupies +0x540 through +0x55f, followed by 256 extra words protecting the newer title's writes through +0x563. Shim recording state starts at +0x960. | `list.rs:107–127,146–147`. The shim asserts +0x540, +0x560 and +0x960 in `src/list.rs`. |
| A device created with the Device11 IID selects newer tables. The old list's ExecuteIndirect slot is +0x1d8 and the new one is +0x1e8. VIctory's old queue has Signal at +0x70, CopyPageMappingsBatchX at +0xe8 and PresentX at +0xf0. The new offsets are +0x80, +0xf8 and +0x100. Execute stays at +0x50. The second execute form moves from +0x108 to +0x118. The two ABI generations share the data prefix. | `device.rs:151–169`, `list.rs:2333–2376`, `queue.rs:35–45,1252–1296` |
| The queue's inline list type is at +0x10. A present plane has a token, a count and a resource-array pointer in a 24-byte prefix. The newer plane stride is 72 bytes. Page-mapping batches contain a destination, a range count and a pointer to 12-byte range entries. | `queue.rs:25–45,647–669,1160–1187` |
| A fence's 64-bit value is at +0x10. Its GPU address is the address of that word. | `fence.rs:31–39,89–93,153–159` |
| The descriptor heap prefix is the header, a 16-byte description and the start address at +0x20. VIctory recognizes caller-supplied memory through the 16-byte placement pair after the description. The shim reads that pair for Device11. That IID test for descriptor placement is an inference from the old/new description comment. | `descriptor.rs:28–62,1710–1745,1781–1790` |
| The eight-word pipeline packet starts at +0x10. The shim initializes it to zero, as VIctory does. | `pipeline.rs:417–433,591–602` |
| Heap methods return a description and resource methods expose the CPU address as the GPU address. Placed objects keep their heap alive. The shim uses process-local backing for committed allocations and keeps caller addresses unchanged for the address form. | `resource.rs:68–99,1068–1119,2834–2874,2943–2984,3146–3190,3207–3274` |

**Sourced feature replies.** Options returns the 16 words from `device.rs:246–263`.
Architecture accepts node 0 and sets tile-based = 0, UMA = 1, cache-coherent UMA = 1
(`device.rs:294–304`). Feature levels return the highest requested value no greater
than 0xc200 (`device.rs:100–101,327–349`). Format masks are 0x7fffffff and 0xffff
(`device.rs:306–314`). Multisample reports one quality level for 1, 2, 4 or 8 samples
(`device.rs:315–323`). The shim uses the one-node value from `device.rs:230–232`.
The shim's queue timestamp-frequency reply matches the 100 MHz in `queue.rs:815–823`.
Queue record timestamps are monotonic CPU nanoseconds as specified by
`tessera-proto/src/queue.rs:1–6`.

## Slot coverage

`tools/generate-shim-slots.py` generates the slot metadata (name, argument count and
whether the VIctory fork fills the slot) from a census file whose path is given as an
argument. The census is kept outside the repository and the script has no other
input. Rows whose method name has no public source are named `slot_<index>`. A missing
HRESULT method logs once and returns `E_NOTIMPL`. Void and value-returning stubs log
once; the return class of each stub is written in `object.rs` next to the stub and is
not listed here.

**Measured.** Comparing the installed offsets in `list.rs` with the 69 rows marked
`yes` found every row covered. Nine are common identity, private-data or type
methods. The other 60 append a typed list record. The reader tests cover independent
list generations, pointer input ownership, heap/descriptor aliasing, the page-mapping
batch and refcounts.

## Descriptor encoding and trace limits

**Sourced implementation.** A view or sampler slot begins with three little-endian
32-bit words, `vVIE`, a per-device view index and generation 1. These are
`ViewRecord::Entry` words from `tessera-proto/src/views.rs:84–90`. Each new index
stores a `DefineView` entry and queues that definition for the backend. Indices
aren't reused. CPU and GPU handles are the same address. Strides are 32 bytes for
view heaps, 16 for samplers and 128 for render or depth targets, as in
`descriptor.rs:916–925`. Copying slot bytes preserves the token.

A target slot uses the same first three words, then the view kind (6 = render target,
7 = depth/stencil), the 32-bit resource id, the description-present bit and six
description words. The shim writes 48 bytes of the 128-byte slot. It can inline
a target's resource and description into a list record by reading that slot
directly, with no view-table lookup. The two extra `DefineView` kinds are shim
extensions. The trace reader decodes them structurally. Replay needs to treat the
inlined target views as authoritative and define the target kinds if it reads the
extension. The null traces contain call records and object definitions without page
snapshots.

**Protocol gaps and workarounds.**

- `record.rs:379–452` gives the proto writer a caller-owned fixed slice. A list
  reserves 4,096 words and grows when the slice fills. It retries the typed encode
  without exposing a partial record. The trace checker requires an opening Reset
  for each submitted recording (`scan.rs:360–368`), so list creation records one.
  IUnknown, object metadata and GetType have no list opcodes and are answered by
  the object itself.
- `calls.rs:272–275` can carry address, comparison and reference for memory waits.
  Wait32's mask and flags and Wait64's flags have no fields. The shim records the
  representable inputs. `queue.rs:61–66,86–90` carries the first resource per
  present plane and the fence/value for Signal, so the extra plane resources,
  present settings and second signal form sync settings are unavailable in replay.
- `calls.rs:729–779` expects raw enhanced barriers. The shim copies bytes using
  its group stride table. Texture and global strides are guesses from the PC ABI.
  Buffer stride 40 is sourced from `list.rs:2344–2348`. Resource pointers inside
  these bytes still need a canonical id representation for replay.
- `pack.rs:249–282` defines protocol items without C layout. The shim converts
  incoming viewports, rectangles and barriers into items on the stack for common
  counts, with heap fallback for larger inputs. The record length is a 16-bit word
  count (`record.rs:19–20,331–351`). An oversized list command is reported by Close.
- `create.rs:263–294,371–378` and `chunk.rs:259–306` support hashed shader
  references and separate shader chunks. The shim has no permitted hash dependency
  change within this work's Cargo.lock ownership. It copies stage bytes into the
  definition as stage subobjects for now. Stream input element names are copied.
  Pointer-bearing or unknown state tails aren't translated. Plain graphics creation
  captures the root and five shader bytecodes in the head that VIctory reads
  (`pipeline.rs:39–52,606–625`). The renderer needs canonical shader chunks and
  the rest of the state for exact replay.
- `CreateResource` records an address and size. The shim currently determines
  texture sizes from linear footprints for a subset of formats. Exact console
  tiling, DCC and multiplane sizes require the formats/pool integration. It records
  CopyPageMappings as a request. Alias operations require a live page table.
  The null backend acknowledges fence waits without holding later work.

## Wine and Linux verification

The exact Wine command and stdout/stderr, and the Linux trace checker and stats
output, are in [the Wine self-test record](../../crates/tessera-shim/tests/wine/README.md).
The Wine command exited 0 and emitted this combined output.

```text
target-remap wineserver started (VICTORY_WINE_VIEW_INDEX=0)
ID3D12Device11::SetStablePowerState at offset 0x140 is not written
older layout: frame recorded and released, trace older.tfr
newer layout: frame recorded and released, trace newer.tfr
shim-selftest: OK
```

Both traces contain one frame, one indexed draw and one dispatch. The C test uses
the exported IID data for the old device and the Device11 IID for the new one, then
calls methods by raw offset. It also checks the fence value directly and that an
unwritten HRESULT method returns `E_NOTIMPL` on both calls while logging once.

**Measured on Linux**, with `CARGO_TARGET_DIR=/tmp/tessera-shim-linux`:

| Command | Result |
| --- | --- |
| `cargo build --locked` | Finished the dev profile with exit 0. |
| `cargo test --locked -p tessera-shim` | 8 passed, 0 failed. |
| `cargo test --workspace --locked` | 365 passed, 0 failed, 7 ignored. The vendored shader crate emitted 7 test-build warnings. |
| `cargo clippy --locked -p tessera-shim --all-targets -- -D warnings` | Finished the dev profile with exit 0. |
| `python3 tools/generate-shim-slots.py --check` | Exit 0. |

## Corrections and integration

`architecture.md:260–268` calls records fixed-layout. Their prefix and per-opcode
layouts are fixed. Payload lengths vary for viewports, constants and other arrays.
The hand-off described at `architecture.md:270–283` is represented here by a trait
with synchronous borrowed batches. The native-library transport is still disconnected.

`research/03:61,72,230–233` describes VIctory's singleton and the older queue
offsets. The version check in `device.rs:134–147` warns and continues. The page batch
and PresentX slots shift by two on newer queues. The root serializers described in
`research/03:230` are Windows host calls in VIctory (`root.rs:54–75,95–170`).
The shim also loads those exports from Windows `d3d12.dll`. The Wine frame test
exercises device creation and the IID data export. It does not call the serializers.

The HLE integration should link tessera-shim's rlib and bind the six exports listed
in `victory-hle/src/modules/d3d12x.rs:105–134`, removing the old creation-time GPU
allocator, mapper and failure callbacks at `d3d12x.rs:20–34`. The other dependencies
listed in [research/03 §1.2](03-loader-hle-seams.md#12-everything-outside-victory-gpu-that-uses-victory_gpu-measured-grep--rn-victory_gpu-over-cratesapps)
need replacement or removal before deleting the GPU crate. Connect batch submission
to the native renderer, supply durable recording data and completion updates, then
route XMem allocation, aliasing and frees through the pool as in research/03 §3.
A first title integration needs to verify the descriptor placement assumption,
graphics stream layouts, frame controls and real shader data.
