# 41. Frame 1 named bytes by page kind

**Measured (one CPU-only dry replay, 2026-11-29).** Physical IDs backed **94.79%** of the 1,109,330,189,782
named buffer bytes counted, including bytes with no page in the denominator. The dry replay finished one
present with 23 executes, 5,873 draws and 3,513 dispatches. The 1,245,184-slot view heap was **entirely
physical** in all 22 executes that synced it. Each observation covered 39,845,888 bytes at 32 bytes per slot.

**Sourced.** The 41% to 72% interval in [research/34 §3.3](34-shared-memory-open-questions.md#33-which-gpu-read-allocations-sit-where-existing-measurements-other-builds)
describes an allocation census in an older build. The frame 1 result weights each named range by its uses.

## Measured byte counts

| Kind of use | Physical bytes | Private bytes | Bytes with no page |
|---|---:|---:|---:|
| Vertex buffer | 368,688 | 49,836,008 | 0 |
| Index buffer | 0 | 12,425,020 | 0 |
| Root SRV | 465,489,808 | 19,595,264 | 23,012,848 |
| Root UAV | 0 | 0 | 0 |
| Root CBV | 0 | 0 | 0 |
| Descriptor buffer | 1,051,086,960,168 | 57,672,159,872 | 0 |
| Indirect arguments | 36,708 | 48,036 | 0 |
| Indirect count | 0 | 0 | 0 |
| Buffer copy source | 102,210 | 2,064 | 0 |
| Footprint copy source | 0 | 153,088 | 0 |
| **Buffer subtotal** | **1,051,552,957,582** | **57,754,219,352** | **23,012,848** |
| Descriptor texture | 114,189,395,456 | 87,491,201,024 | 0 |
| Texture copy source | 52,428,800 | 19,661,568 | 0 |
| Address copy source | 0 | 0 | 0 |
| **All named ranges** | **1,165,794,781,838** | **145,265,081,944** | **23,012,848** |
| View heap backing, per observed split | 39,845,888 | 0 | 0 |

**Measured coverage.** The output reports 7,831 wide-heap draws or dispatches (83.4%), 0 unavailable shader
uses, 2,523 unresolved descriptor uses and 276 unsized ranges. The totals include the resolvable static
references from wide-heap calls. The view heap backing row is outside the buffer subtotal and all-ranges total.

## Commands and output

**Measured.** From the repository root, the release build completed and the dry replay exited 0. The
count-only output is in `<work>/tessera-data/r41-page-kinds.txt`.

```sh
export TESSERA_DRY=1
export CARGO_TARGET_DIR="<clones>/tessera/target-codex"
export DXIL_SPIRV_DIR="<work>/tools/dxil-spirv-new/build"
cargo build -p tessera-replay --release --features tessera-replay/dxil-spirv --offline

set -e -o pipefail -o noclobber
export TESSERA_DRY_FRAMES=1 TESSERA_DRY_PAGE_KINDS=1
{
  target-codex/release/tessera-replay \
    "<work>/tessera-traces/20261128-172833/trace-1795876185.tess" \
    | awk '/^page-kinds: / || /^summary: executes /'
} > "<work>/tessera-data/r41-page-kinds.txt"
```

**Measured.** With the same `TESSERA_DRY` and `CARGO_TARGET_DIR`, the test command reported 138 passed,
0 failed, 3 ignored and 5 filtered out outside the sandbox. The sandboxed invocation failed the existing
self-memory test. Strict Clippy exited 0.

```sh
cargo test -p tessera-render --lib --offline -- \
  --skip device::tests --skip compose::device_tests --skip tests::counts_records_per_opcode
cargo clippy -p tessera-render --all-targets --no-deps --offline -- -D warnings
```

## What the counter measures

- **Code (`crates/tessera-render/src/dry_mem.rs:134`, `crates/tessera-proto/src/memory.rs:15`).** Split each
  span at page boundaries and classify the overlapping bytes by the current mapping. A mapped ID with no
  captured contents still counts as physical or private. The no-page column includes holes and ranges with
  no recorded address.
- **Code (`crates/tessera-render/src/dry.rs:1264`, `:1299`, `:1360`, `:1772`).** Count full bound vertex spans
  on direct and recognized indirect IA draws, and full bound index spans on indexed draws. Count each
  named root slot and descriptor slot per draw or dispatch.
  Shader stages that name the same descriptor slot in a call share one count for that slot. Separate views,
  repeated calls, aliases and overlapping ranges can count the same backing bytes again. Heap backing is
  sampled when the dry replay syncs a shader-visible view heap.
- **Code (`crates/tessera-render/src/dry.rs:1278`, `:1299`, `:1360`, `crates/tessera-render/src/dry_desc.rs:302`).**
  Root views use the dry replay's buffer bounds and root window caps, with a 64 KiB fallback if no buffer
  covers the address. Indirect spans use stride times the declared maximum count. The texture span is the
  whole recorded footprint or console layout size, even for views of selected mips or slices. Texture
  copies use the source footprint and can include untouched rows, slices or padding.
- **Code (`crates/tessera-render/src/reach.rs:34`, `crates/tessera-render/src/dry.rs:1299`).** Shader-computed
  addresses and run-time descriptor indices are outside the static census. Named UAV ranges can include
  writes. The result describes named spans in this trace, so the physical share of bytes actually read by
  the GPU remains unmeasured.
