# 08. First real frame (2026-11-28)

Status: in progress. Written as the work goes; the next agent continues from "Next action" at the end.
Every number says the command that gave it. Trace: `<work>/tessera-traces/20261128-170827/trace-1795874988.tess`
(game data, outside the tree). Outputs under `<work>/tessera-data`.

## Fact 1: what the driver says about the fault (measured)

Command: `TESSERA_ADDRS=1 TESSERA_SPLIT=1 target/release/tessera-replay <trace>` (release, `--features dxil-spirv`).
- RADV prints on the loss: `GPUVM fault detected at address 0x8000049bf000`, `CLIENT_ID: (SQC (data)) 0xa`, `RW: 0`
  (a read), `PERMISSION_FAULTS: 3`, `MAPPING_ERROR: 0`. The run in `tessera-data/r8-a.txt` and a second run gave the same address.
- `journalctl -k` is readable without sudo (`dmesg` is not: "Operation not permitted"). It holds amdgpu lines of the
  earlier replay runs: `[gfxhub] page fault ... in page starting at address 0x00008000049bf000 from client 0x1b (UTCL2)`,
  `ring gfx_0.0.0 timeout`, `Ring gfx_0.0.0 reset succeeded`. Same address as RADV's.
- The address is 48 bits; Vulkan device addresses on this driver are sign-extended: 0xffff8000049bf000.
- Added debug print (`TESSERA_ADDRS=1`, in `world.rs`, `device.rs`, `lists.rs`) of every host buffer's device address range:
  - sparse mirror buffer (all title memory): 0xffffc00100200000 .. +0x10e2520000 (title 0x10000..0x10e2530000, host base = title base,
    exact reservation)
  - sampler descriptor buffer: 0xffff800000000000..0xffff800000010000 (usage 0x200000)
  - **resource descriptor buffer of the view heap: 0xffff800000200000..0xffff800004201000 (usage 0x400000)**
  - the next buffer starts at 0xffff801383000000.
- The fault address 0xffff8000049bf000 is NOT in the mirror (so not an unbound title page) and is **0x7be000 bytes past the end of the
  resource descriptor buffer**, offset 0x47bf000 from its start, which is slot 1,170,368 at the 64-byte host stride. The buffer holds
  1,048,576 slots (64 MiB) plus the system set; the title's heap has 1,245,184 slots (docs/research/07). SQC (data) is the scalar
  cache: a descriptor load is a scalar load. So this is a descriptor read past the host heap: candidate (c) of research/07.
- The compute push constants of the 7 compute dispatches issued before the loss hold table byte offsets such as 0xcfffc0 (= slot 425,982)
  in the compute user data; the heap start is 0xa450000. Those are in range, so the faulting index is not the table base itself
  (unmeasured: which index the shader adds to it).

## Fact 2: bisect runs (measured, trace 170827 = `trace-1795874988.tess`)

Common: `export DXIL_SPIRV_DIR=<work>/tools/dxil-spirv-new/build TESSERA_DATA_DIR=<work>/tessera-data`;
`cargo build --release -p tessera-replay --features tessera-replay/dxil-spirv`; binary `target/release/tessera-replay <trace>`.

1. `TESSERA_ADDRS=1 TESSERA_SPLIT=1 tessera-replay <trace>`: same fault, `radv: GPUVM fault detected at address 0x8000049bf000`, read, SQC (data),
   in recording 0 of the first submission (trace recording 453). Fault address is outside the sparse mirror (see Fact 1).
2. Recording 453 holds (from `tessera-trace dump <trace> --list 453`): ResetX, SetDescriptorHeaps (2 heaps), Wait64BitValueX, then 7 compute
   `Dispatch` calls (pipelines 134268922, ...912, ...867, ...861, ...919 (+ ExecuteIndirect), ...912, ...921), Barriers, a Write64BitValueBottomOfPipeX, Close.
   Not one Dispatch as research/07 said.
3. `TESSERA_SKIP_DRAWS=k TESSERA_MAX_DRAWS=k+1 TESSERA_ADDRS=1 TESSERA_SPLIT=1` for k = 0..7 (each run issues only draw/dispatch number k):
   **all eight runs fault at the same address 0x8000049bf000.** Output of the loop: `<scratch>/task-output`.
   Consequence (measured): the fault does not depend on which shader, which descriptor-table handle or which constants the dispatch has.
   The cause is something common to all: descriptor buffer binding, the heap buffer layout, or work done before the first dispatch.
4. `TESSERA_MAX_DRAWS=0 TESSERA_SPLIT=1`: started, exit code 144, output not seen (the coordinator stopped all GPU work). UNKNOWN whether the
   device is lost with zero dispatches issued. This is the next measurement: if no fault, the dispatch binding path is the cause; if fault, the
   recording's other commands (barriers, wait/write of fence values, descriptor sync/uploads before submit) are.

## Hypotheses (all GUESSES until tested; each says what would prove it wrong)

- H1 (guess): the fault is the descriptor read at offset 0x47bf000 = slot 1,170,368 of the resource descriptor buffer (64 MiB for 1,048,576 slots +
  system set), beyond its end (measured addresses above). Same address in all 8 runs means the shader's index is not what decides it. It is more
  likely a read the *binding* causes, e.g. a shader-independent load such as a fixed heap slot, or the descriptor-buffer offset/size used with
  `cmd_set_descriptor_buffer_offsets` (set SYSTEM gets `system_offset`, every other set gets offset 0; if a set layout's size is
  larger than the buffer, a shader that touches the set's tail reads past the end). Wrong if: raising `HEAP_DESCRIPTORS` to cover 1,245,184
  slots and the host buffer to match does not move or remove the fault, or the fault persists with MAX_DRAWS=0.
- H2 (guess, read in code, not run): `HEAP_DESCRIPTORS` is `1 << 20` (layout.rs:286) but the title's view heap has 1,245,184 slots; `DescriptorMirror::heap`
  sizes the host buffer by `min(count, 1<<20) * stride`. Slots above are skipped (descriptors.rs:165). A shader indexing a slot >= 1,048,576 reads past
  the buffer. 7 mutable sets x 1,245,184 = 8,716,288 exceeds `maxPerStageUpdateAfterBindResources` 8,388,606 (research/07 and layout.rs docs);
  whether RADV enforces it for descriptor-buffer layouts is unmeasured. Wrong if: the fault stays after the buffer is enlarged.
- (f) measured by reading code only: the system set (t255/t254/u253) buffer region is zero-filled (`descriptors.rs:110`) and nothing writes real
  descriptors there. A shader reading t254/t255 (raw title-address readers, research/02 section 3) would read through a null descriptor. Not the fault
  here (its address is not near 0). Not yet counted how many shaders use them.
- (e) (read in code): `world.rs:210` shortcut: the mirror BDA is taken from a buffer made without SHADER_DEVICE_ADDRESS. The fault address is not in the mirror
  and descriptors using mirror addresses worked in the scene tests, so this is not this fault (not proven for later ones).
- (a),(b): not tested. Unbound mirror pages read as zeros without fault per architecture.md 5.3 (measured earlier in `experiments/sparse-mirror`); the fault address is not
  in the mirror, so (a) and (b) do not explain this fault.
- (d): 24-word compute limit: affects only conversion (24 shaders rejected); the dispatch pipelines here converted, so not this fault.

## Debug switches added in this round (code on disk, uncommitted)

- `TESSERA_ADDRS=1`: prints the mirror buffer's device address and range (`world.rs`), every host buffer's address range and usage (`device.rs`),
  each push constant block (`lists.rs`, `push`), and each draw/dispatch number with its pipeline object id (`lists.rs`, `prepare`).
- `TESSERA_SKIP_DRAWS=n`: with `TESSERA_MAX_DRAWS=m`, issue only draws/dispatches n..m-1 (counted across the process).
- `TESSERA_DUMP_SPV=<dir outside the tree>`: writes `pipe-<object id>.spv` of the group-0 shader of every used pipeline and prints its user data words
  (added, never run; not built after the last edit either: the build was stopped on request. If it does not compile, the edit in `lists.rs` `prepare`
  just before `let is_gfx` is the one).

## Incident

My replay runs were GPU hang tests by design (each run loses the device). The coordinator reports 15 GPU ring resets between 17:14 and 17:32 and a Hyprland crash
at 17:31:59. `journalctl -k` showed `ring gfx_0.0.0 timeout ... Ring gfx_0.0.0 reset succeeded` for earlier runs. Lesson for the next agent: a replay that is expected to
lose the device must not be run in a loop on the desktop GPU; run one at a time, and ask the user first.

## Second trace

Complete trace `<work>/tessera-traces/20261128-172833/trace-1795876185.tess` (3 frames, finished) exists. Every result above used the
170827 trace. Nothing was run on the new one.

## Next action (for whoever continues, with the user's consent for GPU work)

1. One run `TESSERA_MAX_DRAWS=0 TESSERA_SPLIT=1` (decides H1 versus work-before-dispatch).
2. If it faults: bisect the recording's other commands (barriers, fence writes) and the submit path; check `RADV_DEBUG=hang`.
3. If not: compare binds; try `HEAP_DESCRIPTORS` = 1,245,184 with the mirror buffer sized to match; test with one dispatch on a trivial shader.
4. Steps 3 to 5 of the assignment (frame run, dump targets, timing) and item 5 (24-word compute budget, `aliased` tests) are not started.

## Round 2 (no GPU)

Written 2026-11-28 by an agent under the rule "no GPU work". Nothing in this round created a Vulkan device. Commands that
were run: `cargo build/check/clippy`, `cargo test -p tessera-render --lib table_word` (a pure arithmetic test, body read
first), `sh tools/policy-check.sh`, and `TESSERA_DRY=1 tessera-replay <trace>` (the dry mode below, which returns before any
device code). Outputs: `<work>/tessera-data/dry2-20261128170827.txt`, `dry2-20261128172833.txt` (new
layout), `dry-old-20261128170827.txt`, `dry-old-20261128172833.txt` (old 1,048,576-slot array).

### Correction to Fact 1 (measured arithmetic)

Round 1 said the fault offset 0x47bf000 is "slot 1,170,368 at 64 bytes". Wrong: `python3: 0x47bf000/64 = 1175488`. Retracted.

### 1. Which read lands at offset 0x47bf000 (read-in-code plus measured trace data)

Read in code: `lists.rs` `push` writes, for every user-data word of kind Table, `handle - heap_start` (a byte offset, 32 bytes per
console slot) into the push constants; `layout.rs` and research/02 line 51 say the shader's heap index is that offset / 32;
`descriptors.rs` put slot i at byte i*stride (stride 64, `device.rs` `make_layout`) in a host buffer of
`min(count, 1<<20) * 64` bytes plus a 4 KiB system set (`HeapMirror`, old code); `bind_descriptors` binds every heap set at
offset 0 and the system set at `system_offset` (0x4000000 in the old code). Sets 0 to 7 all alias that buffer, so no set offset,
set size or system offset reads outside it: the old buffer is 0x4001000 bytes and the set layouts are 0x4000000 (64 MiB). The
binding offsets are not the cause (read in code, `lists.rs` `bind_descriptors`).

Measured, by the dry run (`TESSERA_DRY=1`, trace 170827): dispatch #0 (pipeline 134268922, the first dispatch of the trace) has its
root table 0 at handle 0xc82ffc0; heap start 0xa450000; byte offset 0x23dffc0; slot 0x23dffc0/32 = 1,175,550; at stride 64 that is
byte 0x47bff80 of the host buffer. The host buffer is at 0xffff800000200000 (measured in round 1), so the read is at
0xffff8000049bff80, which lies in the page 0xffff8000049bf000 that the driver reported. The eight first dispatches have table
words 0x23dffc0, 0x23dffa0, 0x23dfee0, 0x23dfc40, 0x23dfb80, 0x23dfac0, 0x23dfa00, 0x23df940: byte offsets 0x47bf280 to 0x47bff80,
all in the one page 0x47bf000. That is why every dispatch faulted at the same (page-granular) address when run alone: the driver
reports the page, and all eight tables sit in it. Evidence class: the arithmetic is measured (dry output, the round 1 addresses);
that the shader reads exactly the table's first slot (index = word / 32, no other term) is read-in-code/documentation, not seen in
the shader. The page match is the check that it holds. Whether a read happened at 0x47bff80 itself or elsewhere in the page is
not known.

I can derive the page exactly; I cannot derive the byte within it without the shader's code.

### 2. The dry mode (`TESSERA_DRY=1`)

`crates/tessera-render/src/dry.rs`, called from `tessera-replay/src/main.rs` before any replay code. It reads the file directory,
the shader containers and the timeline chunks (not the page chunks), keeps the root state per list as `lists.rs` does, translates
the shaders the draws use with the CPU translator (no dxil-spirv), and per draw/dispatch checks: heap bound and shader visible,
each Table word (handle in the bound view or sampler heap; slot below the host array), user-data word index below 24, root
constants inside the 32 x 24 state, root view index below 8 and address inside the mapped range, and the set arithmetic.
Settings: `TESSERA_DRY_HEAP_SLOTS`, `TESSERA_DRY_STRIDE` (default 64, measured on RADV in layout.rs, not re-measured),
`TESSERA_DRY_DETAIL`, `TESSERA_DRY_THREADS`, `TESSERA_DRY_FRAMES`. Wall time 34 s per trace, shader translation included.

Old array (1,048,576 slots, what the replay did):
- Trace 170827: 5,697 draws, 3,374 dispatches (9,071 checked). `view table slot past the host array`: 2,462 words; `heap longer than
  the host array`: 1 (the title's view heap, 1,245,184 slots). First case: execute 2, trace recording 456, record 8, Dispatch
  #0, pipeline 134268922, table slot 0 (word 4), handle 0xc82ffc0, heap slot 1,175,550, limit 1,048,576.
- Trace 172833 (3 frames): 17,617 draws, 10,528 dispatches (28,145 checked, presents after executes 23, 54, 91). 10,396 table
  words past the array; first case Dispatch #0, pipeline 134268933, handle 0xcaaffc0 = slot 1,191,934.
New array (1,245,184 slots, what the replay now uses): no table finding on either trace. Highest table first slot 1,228,789
(170827) and 1,245,153 (172833), both below 1,245,184. The words the shader adds after the first slot are not known, so a table
that runs past the end of the heap is not excluded.

Other findings, both traces, not the fault:
- 732 (170827) and 2,416 (172833) user-data words with index 24 and 25 (root kinds Other(260), Other(261)) from compute pipeline
  134217737, first at execute 10: a shader that reads more than the 24 words of a group (the known 24-word limit). Such a shader
  fails conversion. `lists.rs` `push` used to write such a word into the next group's area; it now drops the call with a reason.
- Reserved views t255/t254/u253 read: 4,592 and 14,191 times. They are served by the system set, which is zero-filled
  (`descriptors.rs`); a shader that reads them gets zeros. Not examined further.
- Word kinds filled with 0 by `push` (`_ => 0`): Other(256) 335, Other(257) 40, Other(258) 40, Other(260) 608, Other(261) 608,
  Other(262) 308 on 170827. What they mean was not looked up. Guess: not needed for the first dispatches.
- No unset table (handle 0) was read, no root view address was 0 or outside the mapped range, no shader failed translation.
- 4,990 and 15,375 root views name an address that is in no buffer resource (the replay binds one page for them; an info count).
- No word equals 0x11efc0, 0x23df800, 0x47bf000 or 0x49bf000 as a constant (the fault is not a constant used as an index).

### 3. What I changed

- `device.rs`: `RenderDevice::set_heap_slots(n)`; the heap arrays of the set layouts have n descriptors, not the constant 1<<20.
  `replay.rs` calls it with the largest shader-visible view heap of the trace (from `prescan`, so from the trace's heap object),
  at least `Layout::HEAP_DESCRIPTORS`. Decision on the device limit: 7 mutable sets x 1,245,184 = 8,716,288 descriptors, above the
  `maxPerStageUpdateAfterBindResources` of 8,388,606 (research/07), by 3.9 %. I kept the real size because a shorter array makes
  a read of a real slot lie outside the layout, and no set count or array length below 1,198,372 holds this title. Whether RADV
  refuses such a layout is NOT measured; if it does, `vkCreatePipelineLayout` fails and the error message now names the sizes.
  Fallback if it refuses (not built): one mutable set shared by all variable types (7 times fewer descriptors).
- `descriptors.rs`: the host buffer spans the whole set layout (`heap_count * stride`), so every bound set lies inside its
  buffer. A heap longer than the layout array is an error naming the heap. A slot outside the buffer, and a sampler slot outside the
  sampler buffer, return an error naming the heap and slot; they were `note` plus skip.
- `lists.rs`: `table_word` (new, unit-tested) maps a table handle to its word and names a handle in neither bound heap or past the
  host array; the draw is dropped with that reason (it was an unchecked `wrapping_sub`). `bind_descriptors` checks that the heap
  set, the system set and the sampler set lie inside their buffers before binding. `push` refuses a user-data word index of 24 or more.
- Debug switches of round 1: `TESSERA_ADDRS`, `TESSERA_SKIP_DRAWS`/`TESSERA_MAX_DRAWS` and `TESSERA_DUMP_SPV` all build; I kept them
  (they are one-line, off by default, and the next GPU run needs `TESSERA_ADDRS`). `TESSERA_DUMP_SPV` has still never run.
- Clippy debts in `descriptors.rs`, `objects.rs`, `pipeline_tool.rs`, `tessera-trace/src/main.rs` fixed so the check passes.

Checks: `cargo clippy --workspace --exclude victory-shader --exclude victory-formats --all-targets --no-deps -- -D warnings`
passes, also with `--features tessera-replay/dxil-spirv` (`DXIL_SPIRV_DIR` set). The two vendored crates (`vendor/*`) have 19
clippy findings of their own and I did not touch them, so `cargo clippy --workspace` without the excludes does not pass.
`sh tools/policy-check.sh`: clean.

### 4. Guesses and unknowns

- Guess: with the larger array the first dispatch no longer faults. The page match makes this the leading explanation, but a second
  fault behind the first (a table that runs past the heap's end, the zero-filled system set, an address in a descriptor) cannot be
  excluded without the GPU.
- Unmeasured: RADV's behaviour at 8.7 M descriptors; the 64-byte stride (taken from layout.rs, measured there on RADV); whether
  the title's heap slot index equals word/32 in the translated shaders.
- Unmeasured: the scene tests with the changed buffer size (each shader-visible heap now takes 64 MiB, was min(count, 1M)*64).

### 5. The one replay command to run next (with the user's consent)

    export DXIL_SPIRV_DIR="<work>/tools/dxil-spirv-new/build" TESSERA_DATA_DIR="<work>/tessera-data"
    TESSERA_ADDRS=1 TESSERA_SPLIT=1 TESSERA_MAX_DRAWS=1 target/release/tessera-replay "<work>/tessera-traces/20261128-170827/trace-1795874988.tess"

It issues only draw/dispatch #0 (the dispatch whose table sits at slot 1,175,550). Outcomes:
- Device created, no loss: the page fault came from the short array. Next: raise `TESSERA_MAX_DRAWS` step by step (8, then one recording).
- Error "pipeline layout with 7 mutable heap sets of 1245184 slots ...": the driver enforces the descriptor limit; build the
  single-set fallback.
- Device lost, driver prints a new fault address: compare it with the buffer range printed by `TESSERA_ADDRS` (now
  0xffff800000200000 plus 0x4c01000); an address inside the buffer means a different cause.
- Device lost at the same address 0xffff8000049bf000: this analysis is wrong; stop and re-read.
