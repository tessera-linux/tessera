# Glossary

The [handover](STATE.md) keeps run entries in place as the work changes. Its dated
checkpoint at the top of “Now” gives the current status. The percentages in
[Progress](PROGRESS.md) are estimates of completion.

## Runs and reviews

| Term | Meaning |
|---|---|
| **Live run N / liveN** | A numbered launch of the title under Wine. The run entry gives the renderer settings, date and measurements. Labels such as `livepool1` identify runs of a specific experiment. |
| **Boot or null-backend run** | A title launch in which the facade counts graphics records and completes its work without drawing. `pool1`–`pool4` in [State](STATE.md) are boot-side pool tests. |
| **Blind run** | A live run where the window did not show enough to identify the scene. The notes use matched draw and dispatch counts to compare workloads. |
| **Card run / rN** | An offline replay or test using the physical GPU, with no title process. |
| **R1–R4 (card runs)** | Four early GPU replays of the black final image, varying placed-view handling and texture budgeting. See [research 26, section 8](research/26-black-final-image.md#8-card-runs-1-to-4-2026-11-29-about-0210-to-0220). |
| **Council** | A structured review where independent readers examine and challenge the evidence for a proposed direction. [Example](research/55-council-2026-11-30.md) |
| **Scout** | A read-only investigation of a fork or subsystem. Its findings are candidates for checking in tessera. [Example](research/54-whiplash-scouts.md) |
| **Control / matched draws** | A comparison run or interval with a similar workload. The notes report draws and dispatches per present when comparing live rates. |

## Plans and decisions

| Label | Meaning |
|---|---|
| **M1 / M2** | [Roadmap](roadmap.md) milestones for the shared-memory pool and the trace format, recorder and tools, respectively. |
| **M3** | The Vulkan replay renderer and its timing measurements. |
| **M3 gate / G0** | The M3 gate weighs GPU draw cost, CPU cost per call and the cost of class S memory. G0 is the GPU-cost recheck using a warm replay and a live output-size comparison. The 2026-11-30 decision continued at 1080p output. [Roadmap](roadmap.md#m3-the-replay-renderer-the-gono-go-gate) |
| **M4** | Running the title live with the vendored loader and HLE, shim, native renderer and Wine window. |
| **M5 / M6** | Picture correctness and speed. |
| **R0–R4 (research items)** | R0 surveys forks, R1 inventories API coverage, R2 checks structure layouts, R3 audits GPU behavior and R4 compares memory models. [Systematic plan](SYSTEMATIC-PLAN.md#r-research-read-only) |
| **A1–A8 / T1–T5** | Architecture work items and test work items in the [systematic plan](SYSTEMATIC-PLAN.md). A1 consolidates wire layouts, A3 covers Vulkan object ownership and T3 is the replay baseline. |
| **Gate 1 / 2 / 3** | The systematic plan's checkpoints for the 2D live test, the memory-model choice and the live check of that model, respectively. |
| **D1–D16** | Entries in [Decisions](decisions.md). D15 sets the standard output mode and D16 records the R4 proposal. |
| **W5a / F2 in the current pool plan** | W5a releases the title at the fence in shared mode. The next proposed step, F2, releases it at Execute. [D16](decisions.md#d16-the-memory-model-r4-proposed-open-for-the-user-2026-11-30) |

## Graphics and measurement

| Term | Meaning |
|---|---|
| **HLE / facade / shim** | High-level emulation (HLE) supplies console system APIs. The facade links the vendored VIctory code to tessera. The Windows-side shim implements the graphics entry points and records calls for a backend. [Architecture](architecture.md) |
| **Native backend** | The Linux library loaded into the Wine process. It passes the shim's recorded batches to the Vulkan renderer. |
| **Pool / bridge / mirror** | The pool allocates driver-backed memory in 64 KiB pieces. The experimental bridge maps those pieces at title addresses. A sparse Vulkan buffer called the mirror exposes the mapped ranges to the GPU. [Memory model](architecture.md#5-memory) |
| **Class S / class V** | System memory allocated by the GPU driver and CPU-mappable video memory, respectively. These labels describe pool backing. |
| **Copy stage / staging** | Reading title memory and updating the renderer's copy. `desc_heap`, `desc_buffer` and `root_srv` are names used in the notes for staging call sites. [Copy-stage study](research/38-copy-stage-cost.md) |
| **Descriptor / heap / slot** | A descriptor tells a shader how to access a resource. A descriptor heap is an array of entries for resource views or samplers. In staging notes a slot can also mean a 64 KiB piece of memory. |
| **Trace / replay / dry replay** | A trace records work in a `.tess` file, including calls, object definitions and memory data needed for playback. Replay feeds it to the renderer. Dry replay walks it on the CPU without creating a Vulkan device. [Trace format](trace-format.md) |
| **Tee** | A trace written by the live renderer for a selected span of presents. It captures executed work and staged memory for offline comparison. [Trace format](trace-format.md) |
| **Execute / fence / present** | Execute submits recorded command lists. A fence tracks completion for synchronization. A present is a request to display a frame, used as the counting boundary in the notes even in a run without rendering. |
| **Draw / dispatch** | A graphics command and a compute command, respectively. Both help describe how much work a present contains. |
| **Settling / bottom-of-pipe store** | Settling waits for prior GPU work to complete before proceeding. A bottom-of-pipe store is a write associated with the completion of queued GPU work. |
| **Cost line / stage line / ledger** | `tessera-cost:` reports renderer time by stage and `tessera-stage:` breaks staging down by call site. The frame ledger tracks where the title's presenting thread spends time. |
| **Checkpoint** | In a run, a location reached from a saved game. In the handover, a dated work summary. |
