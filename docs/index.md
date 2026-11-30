# Index

A map of every document in this repository, for a reader (human or agent) who has not
followed the work. The notes are the record; this file is the way into them. The research
notes are numbered in writing order; each line below is the note's own title, shortened
where it was long.

## How to read the notes

- Every claim is labelled **measured** (a command or run is named), **sourced** (a URL or
  document, not re-checked here) or **guess** (labelled so in the notes and kept so). The
  definitions are in [knowledge/README.md](knowledge/README.md).
- **"The user"** in the notes is the repository's owner: the one who runs the title and
  judges the pictures. The notes are third person, written by the agents that did the work.
- Run labels: **liveN** a launch of the title under Wine, **poolN** a boot-side pool test,
  **rN** a card run (offline GPU replay, no title process). The rest is in the
  [glossary](glossary.md).
- Research notes 01–61 are in writing order; those with dates in their titles run from
  2026-11-28 to 2026-11-30. This snapshot is 2026-11-30.
- Citations of `NOTES.md` (with line numbers) point to a private work log that is not in
  this repository. `<work>`, `<clones>` and `<title-dir>` are the external directories named
  in the [README](../README.md).
- Nothing from the title is in the tree ([policy](policy.md)). Traces, caches, logs and the
  title's files live outside it, so the run data in the notes cannot be re-checked here.

## Where things stand

| Question | Document |
|---|---|
| What is this project, and how far is it? | [README](../README.md); [STATE.md](STATE.md), top of "Now" |
| What is done and what is left? | [PROGRESS.md](PROGRESS.md) |
| How is it built? | [architecture.md](architecture.md) |
| Why were the choices made? | [decisions.md](decisions.md) (each entry carries dated change notes) |
| What is planned next? | [roadmap.md](roadmap.md), [plan-2026-11-30.md](plan-2026-11-30.md), [SYSTEMATIC-PLAN.md](SYSTEMATIC-PLAN.md) |
| What may not enter the tree? | [policy](policy.md), enforced by `tools/policy-check.sh` |
| What do the notes' terms mean? | [glossary](glossary.md) |
| What is the trace format? | [trace-format.md](trace-format.md) |
| What did the last review find? | [review-2026-11-28.md](review-2026-11-28.md) |

## Knowledge (distilled facts)

| Note | Subject |
|---|---|
| [README](knowledge/README.md) | Knowledge base distilled from the old emulator's measurements; defines the labels and the machine |
| [01](knowledge/01-where-the-frame-goes.md) | Where the frame goes (old design, this machine) |
| [02](knowledge/02-ruled-out.md) | Ruled out: what was tried and did not help |
| [03](knowledge/03-wine-and-driver-facts.md) | Wine, vkd3d-proton, RADV/amdgpu and kernel facts |
| [04](knowledge/04-the-title.md) | The title: what is known about how it uses the console |
| [05](knowledge/05-open-questions.md) | Open questions that matter for the new design |

## Research notes (chronological)

| Note | Title |
|---|---|
| [01](research/01-victory-replay.md) | What VIctory's replay facility gives tessera |
| [02](research/02-shader-reuse.md) | Reusing VIctory's shader translator, and DXIL to SPIR-V |
| [03](research/03-loader-hle-seams.md) | Loader / HLE / GPU seams in VIctory (earlier private tree) |
| [04](research/04-native-renderer-mechanics.md) | Native renderer mechanics: unix library, threads, Vulkan memory, presentation, descriptors |
| [05](research/05-gpu-time-from-capture.md) | GPU event time from the VIctory capture |
| [06](research/06-shim-windows-build.md) | Windows shim and Wine ABI self-test |
| [07](research/07-first-real-trace.md) | First real trace (2026-11-28) |
| [08](research/08-first-real-frame.md) | First real frame (2026-11-28) |
| [09](research/09-constant-budget.md) | The user data (constant) budget of the push constants |
| [10](research/10-frame1-coverage.md) | Frame 1: what the replay path covers, what the dry run finds, what is missing |
| [11](research/11-radv-descriptor-limits.md) | RADV descriptor limits, vkd3d-proton's heap layout, null descriptors, GPU reset blast radius |
| [12](research/12-indirect-and-textures.md) | Indirect arguments, texture reach, attachment formats, preflight, timers |
| [13](research/13-samplers-and-raw-slots.md) | Samplers, non-record view slots, and writes to unmapped pages (run 3 trace) |
| [14](research/14-gpu-timer.md) | The GPU timer, the batched indirect clamp, texture accounting |
| [15](research/15-m4-plan.md) | Plan for M4, the game on tessera |
| [16](research/16-vendored-hle.md) | The vendored VIctory HLE with a facade |
| [17](research/17-shim-boot.md) | Shim boot: what the title calls up to its first Present, and what the shim does with it |
| [18](research/18-gpu-time-breakdown.md) | Where the 65 ms of GPU time go |
| [19](research/19-first-boot.md) | First boot on the shim |
| [20](research/20-second-boot.md) | Second boot on the shim |
| [21](research/21-live-link.md) | The live link: the native renderer takes the shim's batches |
| [22](research/22-wine-window.md) | A native window from inside a Wine process |
| [23](research/23-loading-assert.md) | The loading assert at +0x4ffd879 |
| [24](research/24-loading-assert-3.md) | The loading assert, third analysis: the list total was rounded to 64 KiB |
| [25](research/25-first-live-picture.md) | First live picture: the picture reaches a window |
| [26](research/26-black-final-image.md) | Why the presented image of frame 1 is black: the data-flow chain |
| [27](research/27-one-window.md) | One window: the picture in the title's own Wine window |
| [28](research/28-frame-brake.md) | The 10 frames a second in the world, the 13.8 GiB of record buffers, and the ledger |
| [29](research/29-virtualquery-cost.md) | What a `VirtualQuery` costs under Wine, and why |
| [30](research/30-page-mapping-cost.md) | What `CopyPageMappingsBatchX` costs and how to cut it |
| [31](research/31-shared-memory-step1.md) | Shared title memory, step 1: declarations, extents, ownership |
| [32](research/32-pool-abi.md) | Pool ABI, version 4 |
| [33](research/33-pool-bridge.md) | The pool bridge: xmem notices to pool overlays (Windows side) |
| [34](research/34-shared-memory-open-questions.md) | Shared title memory: the questions step A leaves open |
| [35](research/35-second-live-run.md) | The second live run |
| [36](research/36-period-cost.md) | The native side's cost per period |
| [37](research/37-third-live-run.md) | The third live run (`live3`) |
| [38](research/38-copy-stage-cost.md) | The copy stage: cost per slot and who asks |
| [39](research/39-other-forks-and-xmem-baseline.md) | Two more forks, and the VIctory-xmem baseline runs |
| [40](research/40-dropped-draws.md) | Dropped draws: `no_mesh_shader` and `indirect_topology` |
| [41](research/41-page-kinds.md) | Frame 1 named bytes by page kind |
| [42](research/42-shader-inflation.md) | Shader instruction counts for six compute pipelines |
| [43](research/43-clamp-cost.md) | The indirect clamp's cost and how to cut it |
| [44](research/44-descriptor-write-cost.md) | The live descriptor writes cost half of a world present |
| [45](research/45-pool-run-plan.md) | Plan: the first pool-bridge run, null renderer |
| [46](research/46-record-and-fence.md) | Live 20 recording and fence costs |
| [47](research/47-flash-frames.md) | The flashing of live 21 and 22: what the pictures and frame times caught |
| [48](research/48-renderer-on-pool.md) | Live renderer on the shared pool |
| [49](research/49-forks-shared-memory-and-exposure.md) | What the forks do for shared GPU memory, descriptor changes and exposure read-back |
| [50](research/50-exposure-inputs.md) | Exposure inputs across three recorded frames |
| [51](research/51-xmem-2773fdf.md) | VIctory-xmem at 2773fdf: what changed, and what bears on tessera's exposure fault |
| [52](research/52-fork-scouts-2026-11-29-night.md) | Fork scouts, 2026-11-29 night: what xmem and the other clones do that tessera lacks |
| [53](research/53-architecture-gpu-and-plan.md) | Architecture review, GPU time, exposure plan and picture method |
| [54](research/54-whiplash-scouts.md) | Whiplash source drop: what bears on tessera |
| [55](research/55-council-2026-11-30.md) | Council review of tessera |
| [56](research/56-council-forks-2026-11-30.md) | Council review of two forks |
| [57](research/57-council-serial-chain-ideas.md) | Council: ideas against the serial frame chain |
| [58](research/58-vktory-scouts.md) | VKtory: what bears on tessera |
| [59](research/59-memory-model-options.md) | The memory model: the options of R4, with evidence |
| [60](research/60-xmem-cd811c1-and-briefing.md) | VIctory-xmem at `cd811c1`: the crash of research/39 explained and corrections |
| [61](research/61-xmem-and-vktory-run-here.md) | VIctory-xmem and VKtory run on the RX 6800 |

## The code

`docs/decisions.md` records choices; this section says only what is where.

**Tessera's own crates** (`crates/`, one line each; detail in
[architecture.md §4](architecture.md#4-crates)):

| Crate | Job |
|---|---|
| `tessera-proto` | Layouts shared by the Windows shim and the Linux renderer: records, ids, pages, trace format |
| `tessera-shim` | Windows side: object tables, record writers, portable D3D12.X call recording |
| `tessera-pool` | The page pool: Vulkan allocations exported as file descriptors, mapped in 64 KiB pieces |
| `tessera-shaders` | Console shader to DXIL (vendored translator), DXIL to SPIR-V, binding layout, disk cache |
| `tessera-render` | The Vulkan renderer: records to commands, descriptor mirror, pipelines, submission |
| `tessera-replay` | Plays a recorded trace through `tessera-render`, reports time per stage |
| `tessera-native` | The Wine unix library: entry table gluing the shim to the pool and the renderer |
| `tessera-trace` | Inspects, checks and makes trace files |
| `dxil-spirv-sys` | FFI declarations for dxil-spirv (built outside this tree) |

**Vendored crates** (`vendor/`): the VIctory loader, console APIs, shader translator and
formats — third-party code, not tessera's. The provenance of every file is measured in
[vendor/README.md](../vendor/README.md) (blob ids against four public forks and the
Whiplash drop). `victory-gpu-facade/` is tessera's adapter between the vendored HLE and
`tessera-shim`. The Windows-side crates are built by `tools/build-windows.sh`, not by a
plain `cargo build`.

**Tools** (`tools/`, from each script's own header):

| Tool | Job |
|---|---|
| `build-native.sh` | Builds the unix library the title loads and places it for the live launcher |
| `build-windows.sh` | Builds the Windows shim and the vendored launcher (cargo-xwin) |
| `run-tessera-boot.sh` | Boot launcher: counts records, draws nothing |
| `run-tessera-live.sh` | Live launcher: batches go to `tessera_native.so`, which renders |
| `run-summary.sh` | One fixed table from a run log |
| `hud-line.sh` | One MangoHud line: the newest `tessera-cost:` period of a live log |
| `mem-sample.sh` | Memory sampler for a live run; reads `/proc` and cgroups only |
| `policy-check.sh` | Scans the tree for what [policy](policy.md) keeps out |
| `generate-shim-slots.py` | Shim slot metadata from a slot census kept outside the repository |
| `gdk/`, `rdc/`, `title/` | PE authenticode and slots, RenderDoc capture analysis, PE static helpers |

**Experiments** (`experiments/`, standalone, each with its own README):

| Experiment | Question |
|---|---|
| `memory-export` | The GPU driver's memory at addresses of our choice |
| `pool-scale` | Does the pool hold at the title's size (about 10 GiB, 168,000 pages)? |
| `rust-unixlib` | A Rust cdylib as a Wine unix library |
| `sparse-mirror` | Can a sparse Vulkan buffer present the title's address range? |
| `sparse-queue` | What limits `vkQueueBindSparse` on RADV, and can bursts be kept off the frame? |
| `vk-placed-map` | Two ways to put driver memory at chosen addresses |
| `wayland-vk-swapchain` | A native Wayland window plus swapchain |
| `wine-window` | A native Wayland window and Vulkan swapchain inside a Wine process |

**The recorder** (`recorder/`): `victory-recorder.patch` patches the VIctory copy into the
tessera trace recorder; `run-recorder.sh` is its capture launcher. The first real trace it
produced is research [07](research/07-first-real-trace.md), the facility itself research
[01](research/01-victory-replay.md).

## What is not in this repository

The notes cite things a reader will not find here. All of them live outside the tree, under
`TESSERA_WORK`, `TITLE_DIR` or `TESSERA_TOOLS_DIR`:

- `NOTES.md`, the private work log (cited by line number in the knowledge docs).
- The title's files, the save data, the Wine prefix and the patched Wine build.
- Recorded traces, replays, pictures and run logs.
- The dxil-spirv build, the RenderDoc captures and the reference forks (`<clones>`).
