# 01. What VIctory's replay facility gives tessera

Scope: read-only study of an earlier private VIctory tree. Nothing was built or run. Every claim below is **measured** (I read the cited code or ran the cited command) unless it is marked **guess**. Paths are relative to that tree unless absolute. `R` = `crates/victory-gpu/src/replay`.

## Short answer

VIctory's replay records the **host D3D12 stream after translation** (host `ID3D12Device`/queue/list calls, translated DXIL, host resource ids), replays it on **real D3D12 on Windows** (or Wine/Proton), and needs a diagnostics build. It is not console-level input. It was never used on this machine (no capture exists, no NOTES.md entry). Its format is useful as a design reference, not as the input format for tessera.

## 1. What a recording contains (on-disk format)

A capture folder `<VICTORY_RECORD>\capture-<n>` holds these files (names from `R/snap.rs:353,358,544,1080-1081`, `R/play.rs:398`, `docs/replay.md:23-28`):

| file | content | evidence |
|---|---|---|
| `frame.bin` | the whole object graph and command streams, see below | `R/wire.rs:582-600` (`Frame::write`, `Frame::read`) |
| `shaders.bin` | shader code, written once per blake3 hash as met | `R/record.rs:296-300`, `wire.rs` `Code{at,len,hash:[u8;32]}` |
| `contents.bin` | memory at frame start: buffers in pieces of up to 32 MiB, textures as all subresources in `GetCopyableFootprints` layout; all-zero ranges are not stored (`file = ZERO`) | `snap.rs:27` (PIECE), `snap.rs:463-520`, `wire.rs` `Content` |
| `deltas.bin` | bytes the CPU (or an earlier submission) changed in memory both sides see, taken before each submission, in 4 KiB pages | `snap.rs:29` (PAGE), `wire.rs` `Delta`, `docs/replay.md:153-156` |
| `present.bin` | the presented picture, for comparing with the replay | `snap.rs:358`, `wire.rs` `Present` |
| `notes.txt` | everything that could not be recorded | `snap.rs:1081`, `docs/replay.md:30-32` |
| `failed.txt` | written if the capture failed | `snap.rs:114` |

`frame.bin` layout: magic `VICFRAME` (8 bytes), `VERSION` u32 (= 1), then one `Frame` struct, plain little-endian, fields in order, `Vec` = u32 count + items, `Option` = bool + value, `Blob` = u64 length + bytes (`wire.rs:1-12, 582-600`). The file states that nothing is kept compatible beyond that number and that it is "read on the machine that wrote it" (`wire.rs:1-4`). `Frame` fields (`wire.rs`, struct `Frame`): adapter name, vendor, device, notes, `heaps`, `resources` (id, placement, `D3D12_RESOURCE_DESC` fields, initial states, name, `idle`, `late`), `roots` (serialized root signatures), `codes`, `pipelines` (parts: root, code blob number, plain data, input layout), `signatures` (command signatures), `descriptor_heaps` (runs of `Slot`), `query_heaps`, `lists`, `submits`, `contents`, `presents`.

Command record types: `Cmd` enum, tags 1 to 33 (`wire.rs`, enum `Cmd`): Draw, DrawIndexed, Dispatch, DispatchMesh, CopyBuffer, CopyTexture, CopyResource, Resolve, ResolveRegion, Topology, Viewports, Scissors, BlendFactor, StencilRef, Pipeline, Barriers, Heaps, RootSignature, Table, Constants, RootView, IndexBuffer, VertexBuffers, Targets, ClearDepth, ClearTarget, Discard, Begin/End/ResolveQuery, Indirect, WriteImmediate, DepthBounds. Each list is `List{kind, commands: Blob}`; a `Submit` names lists by number plus deltas and descriptor-slot writes since the previous submit.

Descriptors: a `Slot` is kind (CBV/SRV/UAV/sampler/RTV/DSV), resource id, counter id, and up to 52 bytes of the D3D12 view description (`wire.rs:207-262`). A constant-buffer view stores buffer id plus offset, not the address. GPU addresses become `Va::At{res,offset}` / `Va::Null` / `Va::Unknown` (`wire.rs`, enum `Va`; `record.rs:2479-2485`).

Sizes: the code states no per-frame figure for the object graph. The doc gives one measured number, on a "made-up frame of a title's size" (12,000 resources, 1.5 million views, 30 submissions, 40,000 calls): the capture is **9 GB** (8 GB card memory, 1 GB CPU-written), 5.4 s with the title stopped, 3-10 ms extra per frame with the recorder on (`docs/replay.md:34-39`). That number is from the doc, not re-measured by me.

## 2. Recording level: after translation (host D3D12)

Measured. The recorder replaces methods in the vtables of the **host** D3D12 objects the host layer created:

- It is started from `crates/victory-gpu/src/host.rs:1037-1039`, right after `create_preferred_device()` made the real device (`host.rs:1032`).
- `R/record.rs:843-870` (`start`) installs shims on `ID3D12Device` and newer device interfaces; `device_table` at `record.rs:943-973` hooks `CreateCommittedResource`, `CreatePlacedResource`, `CreateHeap`, `CreateGraphicsPipelineState`, `CreateRootSignature`, `Create*View`, `CopyDescriptors*`, etc.; `queue_table` hooks `ExecuteCommandLists` (`record.rs:1006-1010`); `list_table` hooks the list methods (`record.rs:1032-1185`).
- `R/hook.rs:1-4` describes the mechanism: an object's method-table pointer is set to a copy with entries changed.
- Pipelines hold DXIL (`Part::Code` with blake3, `wire.rs`); the replay docs name pipelines "with the names the runtime logs and their DXIL hashes" (`docs/replay.md:52-53`). These are shaders already translated from GFX10 by `victory-shader`. **No console shader bytes, no GFX10 ISA, no console resource descriptors or title addresses are in the capture** (measured: the `Frame` struct has no such field; addresses are host GPU VAs mapped to host resource ids).
- Calls made by VIctory itself (clamps, copies, hash passes) are filtered by `ours()` (`record.rs:402`, `of()` at `record.rs:1931`) but calls the host layer makes on the title's behalf are recorded as they were issued to the host device. So draw-splitting, argument clamps, and host-side workarounds are part of the stream wherever they go through the hooked objects. (**Guess**: some host-layer expansions of one console call appear as several recorded commands; I did not trace a specific case.)

Consequence: the stream is already in host D3D12 semantics (D3D12 root signatures, descriptor heaps, host resource ids). The console's own object model is gone.

## 3. Trigger, frames, limits

Trigger (`docs/replay.md:8-28`, `R/record.rs:36-75`, `snap.rs:130-160`):

- Build with `--features diagnostics` (profile `diag`). The whole module is `#[cfg(all(windows, feature = "diagnostics"))]` (`crates/victory-gpu/src/lib.rs:77-78`); the hook call in `host.rs:1038` is also `#[cfg(feature = "diagnostics")]`.
- `VICTORY_RECORD=<folder>` turns it on; `VICTORY_RECORD_AT=<seconds>` or `f<presents>`; a file `<folder>\go` starts it; `VICTORY_RECORD_FRAMES=<n>` (default 1); `VICTORY_RECORD_ALWAYS=1` records lists from the start.
- Lists are recorded while "armed" (a few frames ahead, up to `PATIENCE`=100), then the next whole frame is captured (`snap.rs:33, 130-160`). One capture per process (`record.rs:845-848`). The title is stopped during snapshots: card drained and memory copied at the first submission, drained again before each later one (`docs/replay.md:24-28`).
- CLI: `victory replay <folder> [--loops N] [--timing detailed] ...` (`apps/victory/src/replay.rs`, `apps/victory/src/main.rs:165,244`). This file is the only CLI entry besides the env switches; other `VICTORY_RECORD_*` names in the tree (`VICTORY_RECORD_BESIDE`, `crates/victory-gpu/src/titlewrite.rs:147-152`) are unrelated.

Known gaps and limits (`docs/replay.md:136-158`; code `record.rs:986-1015, 1186-1220`; I read both and they agree):

- Calls logged as not recorded: `CreateReservedResource*`, `CreateCommittedResource1/2/3`, `CreatePlacedResource1/2`, `CreateHeap1`, `CreateStateObject`, `CreateCommandList1`; queue `UpdateTileMappings`, `CopyTileMappings`, `Wait`; list `ClearState`, `CopyTiles`, `ExecuteBundle`, `SOSetTargets`, `ClearUnorderedAccessView*`, `SetPredication`, atomic copies, sample positions, render passes, ray tracing (build, copy, `DispatchRays`, `SetPipelineState1`), shading rate, enhanced `Barrier`, `DispatchGraph`.
- Only the **direct queue** is recorded; other queues' lists are dropped and reported (`snap.rs:64-71`, `record.rs:1913-1925`). Queue waits are not replayed.
- Not kept: multisampled texture contents, textures in CPU-visible memory, texture levels over 256 MB (`snap.rs:485-515`, `docs/replay.md:142-143`).
- **Addresses in memory are not rewritten**: indirect arguments that carry addresses (vertex buffers, root views) are reported and would be wrong (`docs/replay.md:146-148`). Descriptors and root arguments are rewritten.
- Frame-to-frame divergence: shader atomics (the title's culling) produce different results each run; the replay merges copies around words the card wrote itself (`R/play/merge.rs`, `docs/replay.md:109-117`). So a replay is deterministic only with care (`--diverge` tooling exists).
- Format has no compatibility promise (`wire.rs:1-4`).

## 4. Playback

Measured. `R/play.rs` (3584 lines) recreates heaps, resources, pipelines, root signatures, command signatures, descriptor heaps from `frame.bin`, uploads `contents.bin`, then submits the frame `--loops` times on a real `ID3D12Device`, with timestamps for the whole frame, each submission, optionally each command (`play.rs:1-60`, `docs/replay.md:41-56`). It runs **without the game** (`docs/replay.md:3-4`), but:

- It is Windows-API code: `play.rs:7` imports `std::os::windows::fs::FileExt`, and the module is `cfg(windows)`-gated (`lib.rs:77`). It needs a D3D12 device (the same host path that `victory run` uses, so under Wine/Proton it goes through vkd3d-proton, **guess**: not run here, see 6).
- It adds experiments (`edit.rs`: skip clamps, merge barriers, buffers in VRAM/sysmem, per-shader skip, retranslate shaders) and debugging tools (`--pixel`, `--diverge`, `--flow`, `--images`; `R/play/pixel.rs`, `diverge.rs`, `look.rs`).
- Tests: `crates/victory-gpu/tests/replay.rs` and `replay_big.rs`.

So it replays through D3D12, which is what tessera is meant to replace. A Vulkan renderer cannot consume `frame.bin` without a translator from D3D12 objects and DXIL to Vulkan, which is the work tessera wants to avoid duplicating.

## 5. What a console-level recorder would need, and where to hook

Target: every list, queue and device call with arguments, plus the bytes of title memory each call makes the GPU read, plus page-mapping calls. Candidate hook sites, all by reading file headers and function lists (not traced end to end, so the function choices below are **guesses** about the best place; the files and functions exist):

| need | where | note |
|---|---|---|
| list calls with arguments | `crates/victory-gpu/src/list/thin.rs`. With `VICTORY_THIN=1` (`thin.rs:43-58`) each title list call is appended as words (`op` in low 16 bits, length in the next 16, then payload) to a per-list stream, and other threads replay the stream onto a host list in `translate()` (`thin.rs:683-720`) | this is already a console-call-level log, in memory, with copies of what the arguments point at (`thin.rs:20-30`). Dumping `Recording.chunks` before `translate` would give a console-level list stream. Only works for lists that go through thin mode. |
| non-thin list calls | the per-method functions in `crates/victory-gpu/src/list.rs` (93 KB) | **guess**: needed if thin mode does not cover every call |
| queue submission order and fences | `crates/victory-gpu/src/queue.rs:568` (`execute`), `queue.rs:712` (`execute_x`), `queue/behind.rs` (line of submissions) | `execute_x` takes a token and flags, so console submissions carry more than D3D12's |
| descriptors | `crates/victory-gpu/src/descriptor.rs` (82 KB), `port_descriptors.rs`, `port_journal.rs` | record console descriptor writes, not the host views the existing recorder sees |
| resource creation and page mapping | `crates/victory-gpu/src/resource.rs` (175 KB), `tiles.rs` (71 KB, texture tiling/mip streaming), `memory.rs` (53 KB) | mapping calls are in the console API path, not the host's `UpdateTileMappings`, which the existing recorder does not record |
| title memory read by the GPU | `shadow.rs` (card copies of title memory: `card_dirty` 621, `copy_all` 713, `send_copied` 729, `take_snapshots` 1629, `find_all` 1703) and `watch.rs` (write tracking: `writes` 1282, `refresh_writes` 1287, `track` 347, `wrote` 1211) | these already know which pages changed and are copied to the card before a submission; hooking where `shadow.rs` sends dirty ranges would give the "bytes each submission makes the card see" |
| shaders | `crates/victory-shader` (container decode) and `shader_cache.rs` | the console shader container can be saved before translation; this is the part the existing recorder cannot give |
| frame boundaries | present path (`host.rs:9921`, `replay::record::present`) | |

Things that make this harder than the existing recorder: (a) the title makes 45,000 to 60,000 list calls a frame (`thin.rs:6-8`), so the stream is large but cheap; (b) the existing recorder reads back **resource** contents, while a console-level recorder needs **memory ranges** (virtual addresses), because console descriptors and indirect arguments point at addresses, not resources; (c) memory has to be sampled consistently with when the console GPU would read it (the `thin.rs:20-27` comment says list-referenced memory must stay as is until the list has run); (d) the GPU's own writes (compute results used by later draws) are only reproducible by running the frame, which is also what the existing recorder had to deal with (atomics divergence, `docs/replay.md:109-117`).

## 6. Was it used here?

Measured:

- `grep -n -i replay <work>/NOTES.md` returns 4 lines (765, 923, 941, 1254; `grep -c` = 4); all are about "list replay" in the submit thread's own meaning (replaying thin lists on the host), except line 765, which says "use VICTORY_PANEL or the replay to measure" as a to-do. None reports a `victory replay` run or a result.
- `grep` for `VICTORY_RECORD=` and `victory replay` in `<work>/*.sh *.md *.log` returned no matches. The only `VICTORY_RECORD*` hit in NOTES.md is `VICTORY_RECORD_BESIDE` (an unrelated switch, runs 55).
- `find / -xdev -name frame.bin -o -name 'capture-[0-9]*' -o -name contents.bin -o -name deltas.bin -o -name replay.png` found nothing (searched the whole root filesystem; other mounts were not searched).
- The only frame capture found on this machine is a RenderDoc one: `<work>/rdc/world-213753_frame6972.rdc`, directory `rdc` totals 1.3 GB (`du -sh`). That is a Vulkan-level capture (vkd3d-proton output), not VIctory's recorder. Not opened.
- The git log for the replay directory is active upstream (`git log -3 -- crates/victory-gpu/src/replay`: "Replay: buffers placed in heaps opened from title memory are made again ...", "defer clamp scratch copy ..."), so the facility is maintained, just not used here.
- Whether the recorder works under Wine/Proton is **unmeasured**. `docs/replay.md` does not say; the module has tests that need a D3D12 device.

## What this means for tessera

Recommendation: **define a new format; do not reuse VIctory's `frame.bin`.** Reuse its design ideas and, where possible, its code for the memory half.

Why not reuse:

1. It is recorded after translation. Tessera's renderer needs console-level input (console shaders, console descriptors, title addresses, page mappings). `frame.bin` has host DXIL, host views, host resource ids and rewritten addresses (section 2).
2. It cannot be produced without a diagnostics build running on Windows APIs (section 3), and no capture has ever been made on this machine (section 6), so the recorder is untested here.
3. Its own doc says addresses in indirect arguments are not rewritten, and it has no compatibility promise (section 3).
4. Its playback is D3D12 (section 4). That is the thing under replacement.

What to take from it:

- The container style (magic, version, plain little-endian structs; `wire.rs`) is easy to copy. The separate-file split (graph, shader blobs deduped by blake3, contents, deltas, present image) is sound.
- The idea of **per-submission deltas of 4 KiB pages** of memory the CPU changed, and a snapshot at frame start, maps directly to a memory-range recording (`snap.rs`, `deltas.bin`).
- The measured cost (about 9 GB for a title-size frame, 5.4 s stop, `docs/replay.md:34-39`) tells us to expect frames of GB scale if all GPU-visible memory is copied. A console-level recorder that records only the ranges referenced by each call (descriptor targets, index/vertex ranges, indirect args) should be smaller, but that is a **guess**.
- The caveats list (atomics divergence, GPU-written memory, merge copies) is the real risk list for any offline replay.

Concrete plan:

1. Record at the console level from VIctory (in `list/thin.rs` plus `queue.rs`/`descriptor.rs`/`shadow.rs`) by adding a new, separate recorder gated like the existing one (`--features diagnostics`), rather than extending `replay/record.rs`, which hooks host COM vtables and has no view of console state.
2. Store title memory as `(address, bytes)` ranges with per-submission deltas, in the same folder layout as the existing capture.
3. Keep the existing `victory replay` as a baseline tool: a frame captured with it and the same frame captured console-level give two times for the same work (D3D12 on vkd3d-proton vs. tessera's Vulkan), which is exactly the milestone's comparison. Its `--timing detailed` output is a ready source for per-pipeline cost.
4. First measurements to make before building (none exist yet): run one `VICTORY_RECORD` capture on this machine under Proton to see whether the existing recorder works there and what `notes.txt` lists; the user's rule about not running builds during play (memory: no-builds-during-play) means this needs a diag build made first, outside a play session.
