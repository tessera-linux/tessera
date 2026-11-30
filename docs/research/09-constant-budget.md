# 09: the user data (constant) budget of the push constants

Written 2026-11-28. No GPU work: no Vulkan device was created and no replay was run. Every number says how it was
obtained: **measured** (command given), **read-in-code** (file:line) or **guess**.

## 1. The problem

`crates/tessera-shaders/src/layout.rs` gave every stage group 24 user data words in a 256-byte push constant block
(8 root view addresses = 64 bytes, then two groups of 24 words; vertex, mesh and compute use group 0, pixel group 1).
24 compute shaders of the real trace read more, so the converter refused them
(`dxil_spirv.rs`, "Compute reads push constant member N, outside its 24 user data words"), and every dispatch of a
pipeline that uses one of them could not run.

## 2. Measurements (CPU only)

Tool: `crates/tessera-shaders/examples/budget.rs` (new). Command (all three runs under `nice -n 19`, 3 threads):

    DXIL_SPIRV_DIR="<work>/tools/dxil-spirv-new/build" \
    CARGO_TARGET_DIR="<work>/target-budget" \
    cargo build -j 3 --release -p tessera-shaders --features dxil-spirv --example budget
    budget <run 3 trace> "<work>/tessera-data" --threads 3 [--sample 60 --spv-dir D --write-cache]

Input: the 19,104 shader containers of run 3 (`trace-1795876185.tess`). For each, the tool asks the shader cache
(`tessera-data/shaders`); a hit gives the stored module and the translator's user data list, a miss is translated and
converted now. Two numbers per shader: "declared" = highest `UserData::index + 1` of the translator, and "read" = highest
push constant member of the SPIR-V, minus 8, plus 1 (`push_constant_members`). Output files:
`tessera-data/budget-before.txt` (old layout, 4.5 s) and `tessera-data/budget-after.txt` (new layout, 9.2 s).

**Measured, old layout (`budget-before.txt`)**: 19,080 cache hits and 24 misses, all 24 compute and all refused.

Highest user data word + 1, per stage (shaders, max, then words:count):

| Stage | Shaders | Declared max | Read max | Declared histogram |
|---|---|---|---|---|
| Compute | 2,734 | **42** | **44** (after the change; 24 before, because the 24 were refused) | 0:5 5:340 6:820 7:131 8:1054 9:155 10:90 11:44 12:23 13:10 14:5 15:6 16:1 17:12 19:6 20:1 22:1 24:6 25:1 26:8 27:1 28:4 31:3 32:1 36:2 37:2 38:1 42:1 |
| Mesh | 6,685 | 15 | 16 | 10:702 11:526 12:22 13:440 14:2563 15:2432 |
| Pixel | 8,522 | 18 | 20 | 0:268 9:120 10:2859 11:326 12:2 13:14 14:348 15:4471 18:114 |
| Vertex | 1,163 | 18 | 20 | 0:103 9:268 10:232 11:42 12:11 13:2 14:6 15:39 16:4 17:341 18:115 |

The "read" figure is declared rounded up to a multiple of 4 (measured, as aggregates: in compute 340+820+131+1054 = 2,345 shaders declare 5 to 8 and 2,345 read 8; likewise 312 for 9 to 12 and 22 for 13 to 16; the other stages' histograms match the same way). The 24 refused containers declare 25, 26 (x8),
27, 28 (x4), 31 (x3), 32, 36 (x2), 37 (x2), 38, 42 and read 28 to 44 words. 7 compute shaders read exactly 24 and
fit before the change. The earlier dry-run finding (pipeline 134217737 reads words 24 and 25) is consistent with this
range; which container that pipeline uses was not looked up.

Scope: these are the shaders of the pipelines the game created in that one recording, not necessarily every shader of the
title. A different level or a later patch can hold a compute shader that reads more (guess: unmeasured).

## 3. Options

| Option | What it takes | Cost |
|---|---|---|
| A. Compute uses both user data blocks (48 words); graphics stays at 24 per group | Layout constants and one limit check in render | Nothing in the push block; 4 words of headroom at 44 |
| B. Bigger push block | `maxPushConstantsSize` must allow it | The 256 comes from `layout.rs`'s own comment "on RADV here"; the repo holds no copy of the vulkaninfo output (the file named in research/04 section 5 was not found), so a limit above 256 is **not established**. 256 bytes is also the largest value any profile in `tools/vkd3d-proton/profiles/PROFILES.md` requires. I did not run vulkaninfo (rule). |
| C. Spill words past the budget into a buffer read through a device address in the push block | Render must write a per-dispatch spill buffer; translator remap callback must route user data words above N to it; spirv code changes | Two root view slots' worth of push space or a new slot, one more memory read per use, a buffer per dispatch |

**Chosen: A.** It needs no extra bytes, no device limit, no new buffer, and it covers the measured maximum (44 of 48).
A compute pipeline has no pixel stage, so group 1's 24 words (push constant words 40 to 63 of the block, directly
after group 0's) are free during a dispatch; read-in-code: `push` fills groups 0 and 1 from the pipeline's own shaders and builds the 64-word array fresh per call (`lists.rs:849`, `let mut w = [0u32; 64]`).

**What would prove A wrong:**
1. A compute shader (in this title or a later trace) that declares more than 48 words. The converter then refuses it
   with the same message (and `dxil-spirv` itself refuses at 48: measured in `tests/backend.rs`, "Root constant CBV is
   accessed out of bounds (56 > 56)"). Then C is the way; B only if `maxPushConstantsSize` is measured above 256.
2. A graphics shader above 24 words per group (largest measured 18 declared, 20 read).
3. On the card: a compute dispatch whose results differ because the render side wrote words 24 to 47 to the wrong place
   (for example into group 1 as the pixel group of the previous draw is kept). Test below (GPU, not run).

## 4. What changed in `tessera-shaders`

- `layout.rs`: new `Layout::COMPUTE_USER_DATA_WORDS` (= `USER_DATA_GROUPS * USER_DATA_WORDS` = 48) and
  `Layout::user_data_words(stage)` (48 for `Stage::Compute`, else 24). `USER_DATA_WORDS` stays 24 and the push block
  stays 256 bytes. Docs updated; new unit test `compute_gets_both_blocks_and_nobody_else_does`.
- `dxil_spirv.rs`: the post-conversion check uses `Layout::user_data_words(stage)` instead of 24 (the message now
  names 24 or 48).
- `tests/backend.rs` + `tests/common/programs.rs`: new CPU test `compute_may_read_the_whole_user_data_area_and_no_more`
  (a hand-assembled compute shader whose table pointer is user data dword 42 converts; dword 48 is refused) and the helper
  `compute_with_table_at` / `alu_one_thread_with_table_at`.
- `examples/budget.rs` (feature `dxil-spirv`) and the dev-dependency `tessera-proto` (with `std`) in `Cargo.toml`: the
  measuring tool. CPU only.
- `Layout::VERSION` is **not** bumped. Reason, read-in-code: the converter is given the same remap and the same word
  count (48) as before; only the acceptance check after conversion changed, so no shader that converted before changes.
  Measured: 319 of the cache's shaders re-converted (every 60th container) gave byte-identical SPIR-V words (319 same,
  0 different, 0 failed). A bump would have invalidated the 2.2 GB cache for nothing.

## 5. Re-conversion results (CPU, measured)

- The 24 refused containers: 24 of 24 convert now; their modules read 28 to 44 words (listing in
  `tessera-data/budget-after.txt`). They are also written to the shader cache (`--write-cache`), 19,104 of 19,104
  containers are now cached.
- `spirv-val --target-env vulkan1.3 --scalar-block-layout` over the 24 plus the 319 sampled modules (45 compute, 123 mesh,
  136 pixel, 15 vertex): 343 of 343 pass (files in `tessera-data/budget-spv`).
- Total: 19,104 of 19,104 containers have a module. spirv-val of the full set was run before for the 19,080 (research/07);
  the 24 are new and pass.

## 6. The change `tessera-render` must make (not done; another agent owns the crate)

1. `crates/tessera-render/src/lists.rs` `push`, the loop at about line 859 (line numbers drift: another agent is editing the file): the per-word guard

       if u.index >= Layout::USER_DATA_WORDS {

   must use the stage's limit. For a compute call (`!graphics`) the limit is `Layout::COMPUTE_USER_DATA_WORDS`; for a
   graphics call it stays `Layout::USER_DATA_WORDS`. Also its message ("past the {} words of a stage group") should print
   that limit. Nothing else in `push` has to change: group 0 words are written at `w[16 + index]`, so index 24 to 47
   lands at `w[40..64]` inside the 64-word array and the 256-byte `bytes` copy (read-in-code, `lists.rs:849` the 64-word array, `:906` the 256-byte copy).
   Group 1 of a compute pipeline is empty (compute has no `group1`), so nothing overwrites those words.
2. `crates/tessera-render/src/dry.rs` about line 446: `if index as usize >= ROOT_DWORDS` (24) must be 48 when the shader's
   stage is compute (`subobject::CS`), and the "push_words" bookkeeping index `base + index` already works for group 0 up
   to 47 if `push_words` has 64 entries (`dry.rs:434`), enough. Its message mentions "the 24 of a stage group".
3. No change to the push constant range (`device.rs:390`, `PUSH_CONSTANT_BYTES` = 256) or to any pipeline layout.
4. The shader cache needs no rebuild; entries of the 24 are already written.

## 7. Unverified without the GPU

- That RADV creates compute pipelines from the 24 modules (only `spirv-val` was run).
- That the 24 dispatches compute the right values with words 24 to 47 delivered; nothing was dispatched.
- The value of `maxPushConstantsSize` on this card: not measured in this round (not needed by option A).
- Whether a graphics draw that follows a compute dispatch sees stale words in group 1: `push` rebuilds the whole array
  per call and compares with the last pushed block (`lists.rs:901`), so it re-pushes when the words differ
  (read-in-code); not run.

GPU tests to run later (with the user's word): `cargo test -p tessera-shaders --features dxil-spirv --test gpu`
(hand-made compute and draw tests through push constants; uses a Vulkan device), the `pipelines` example
(`cargo run --release --features dxil-spirv --example pipelines -- <dxil dir>`, creates pipelines on the driver) and a
replay of the first execute of trace 2 with `TESSERA_DRY` off, once render has the change in section 6.

## 8. Not done

- `docs/architecture.md` line 317 still says "24 words of constants for each of two stage groups; the dump's shaders
  use at most 4 and 20": it needs "compute may use all 48" (not my file).
- A test that a vertex or pixel shader above 24 words is refused: no hand-assembled graphics program exists in
  `tests/common` (only compute).
