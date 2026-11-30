# GPU event time from the VIctory capture

**Measured.** On the AMD Radeon RX 6800 (RADV NAVI21), five counter replays of frame
6972 returned **69.60788–69.90508 ms** summed across the draws and dispatches attributed
to the title as VIctory issued them. All timed events together summed to
**194.41564–195.28344 ms**. These are sums of per-event GPU timestamp intervals.
A frame-boundary GPU timestamp span was unavailable from this counter. Overlapping
intervals can count some time multiple times, and gaps between intervals can go
uncounted.

## Method

- **Sourced.** This is the Vulkan capture from VIctory Run 15, 2026-11-24,
  through vkd3d-proton `30b0eb9`. The roughly 98 ms, 5,850-draw live
  reference comes from the later Run 57. Run 15 notes (`<work>/NOTES.md:212`)
  · Capture stack (`<work>/NOTES.md:220`)
  · [Run 57 baseline](../knowledge/01-where-the-frame-goes.md#how-the-frame-time-moved-across-runs)
- **Measured.** `renderdoccmd version` printed `renderdoccmd x64 v1.46 built from e4bd23b671d3d5a747ff5221dbe08a63eb6ca200`.
  `pacman -Q renderdoc python vulkan-radeon` identified versions
  `1.46-1`, `3.14.8-1`, and `1:26.2.5-1` respectively. The collector
  read writer version `1.46` from the capture header. The Arch package lists
  no standalone Python bindings. `renderdoccmd help` lists a preview-window
  replay and no Python subcommand. `qrenderdoc --help` with Qt offscreen
  lists `--python` for running a script at startup.
- **Measured.** The successful run used the Python bindings embedded in
  `qrenderdoc --python` with `QT_QPA_PLATFORM=offscreen` and the prior
  privacy preference in a scratch configuration. Replay printed
  `OpenFile <Result: 'Success'>`, `OpenCapture <Result: 'Success'>` and
  `Degraded False`. Both the captured and selected replay device were
  `AMD Radeon RX 6800 (RADV NAVI21)`, PCI `1002:73bf`, RADV
  `Mesa 26.2.5-arch1.1`. The log recorded creation of the replay device
  from the matching device at index 0. RenderDoc replay log (`<scratch>/RenderDoc/RenderDoc_2026.11.28_15.32.39.log:58`)
- **Measured.** Each sample is a separate call to
  `FetchCounters([GPUCounter.EventGPUDuration])` on one open capture.
  All five calls used RenderDoc's default replay optimisation and returned
  14,317 unique event IDs with finite positive values
  in seconds. The launcher and collector gate GPU work on
  `pgrep -f '(diag|release)/victory.exe run'` returning no matches. The
  initial process saved all samples, then its metadata walk hit
  `IndexError: list index out of range` on a synthetic action lacking a
  valid chunk index. A metadata-only replay using the corrected collector
  completed the join. Five timing CSVs and progress (`<scratch>/timing`)
  · Metadata and replay log pointer (`<scratch>/rdc/metadata.json`)
- **Sourced.** RenderDoc records top-of-pipe and bottom-of-pipe Vulkan
  timestamps around timed actions and converts the delta using the device
  timestamp period. The RADV replay log reports that optional AMD performance
  counters failed to initialize. The Vulkan timestamp counter succeeded.
  [RenderDoc timestamp callbacks](https://github.com/baldurk/renderdoc/blob/v1.46/renderdoc/driver/vulkan/vk_counters.cpp#L782-L812)
  · [Seconds conversion](https://github.com/baldurk/renderdoc/blob/v1.46/renderdoc/driver/vulkan/vk_counters.cpp#L1188-L1202)
  · Replay log (`<scratch>/RenderDoc/RenderDoc_2026.11.28_15.32.39.log`)

Run from the tessera root with `RDC_FILE` pointing to the existing capture and
`RDC_MAP` pointing to the existing `csall-map.txt` in the old project's
RenderDoc scripts directory. Use the scratch path printed by the collector
as `REPLAY_DIR`.

```sh
tools/rdc/collect.sh "$RDC_FILE" 5
python3 tools/rdc/analyze.py "$REPLAY_DIR" --map "$RDC_MAP"
```

**Measured.** For the split collection in this report, the equivalent
offline command is the one below. The original five timing CSVs, action
metadata and per-event analysis remain in their respective scratch directories.

```sh
python3 tools/rdc/analyze.py "<scratch>/timing" \
  --metadata "<scratch>/rdc" --map "$RDC_MAP" \
  --out "<scratch>/timing/verified-analysis"
```

The analysis writes `events.json` with the reason for each attribution and
`summary.json` with the aggregates and counter coverage.
[Collector](../../tools/rdc/collect.py) · [Launcher](../../tools/rdc/collect.sh)
· [Analyzer](../../tools/rdc/analyze.py)
· Measured summary (`<scratch>/timing/verified-analysis/summary.json`)

## Classification

**Measured.** All timing rows joined by event ID. The action tree had 114,445
entries. Counters covered 5,075 draws, including 4,454 Vulkan mesh draws,
7,419 compute dispatches, 1,819 RenderDoc copy actions, three clears and a
presentation blit. RenderDoc flags the blit as a resolve. All 3,732 timed
mesh-indirect events had distinct command chunks, and no timed row was a
`MultiAction` parent. There is also one untimed `vkQueuePresentKHR` event.
The remaining 100,127 action entries had no counter rows.
Action inventory (`<scratch>/rdc/actions.csv`)
· Joined event records (`<scratch>/timing/verified-analysis/events.json`)

**Sourced.** vkd3d-proton emits bracketed stage and DXIL hash labels when
binding an application PSO, including emulator PSOs. The analyzer takes a
matching stage label from the action's marker scope or the nearest compatible
shader label pending in that scope. An otherwise unknown event may inherit
attribution from another event with the same bound pipeline and work kind
when their class evidence agrees. Copies are evaluated using their source and
destination resources and scoped operation labels. The previous shader
label is insufficient for a copy. [PSO marker generation at vkd3d-proton 30b0eb9](https://github.com/HansKristian-Work/vkd3d-proton/blob/30b0eb9/libs/vkd3d/command.c#L13080-L13127)
· Prior compute map and limits (`<work>/NOTES.md:243`)

| Class | Evidence and decision |
|---|---|
| A. Title as issued | Exact FNV matches to prior title shader mappings, or a documented title mesh opcode with a mesh-stage PSO in the render pass and no internal-work marker. The mesh attribution for unmapped hashes is an inference from the opcode and scope. Includes the full draw interval when VIctory substituted its debug PS. Unidentified VS/PS-only draws and unmatched compute stay in C unless the same bound pipeline corroborates A. |
| B. Added work | The exact `[CS c35d9c709f03dcce]` marker identifies the clamp from Run 15, also seen on bound pipeline 95134. One vkd3d copy helper emitted a draw inside `CopyRenderPass`. It is counted as a draw by opcode. Snapshot, compare, hash and conversion GPU work had no separate verified match. Clamp identification (`<work>/NOTES.md:240`) · Later VIctory clamp source (`<clones>/<private-tree>/crates/victory-gpu/src/indirect.rs:308`) · [vkd3d copy helper](https://github.com/HansKristian-Work/vkd3d-proton/blob/30b0eb9/libs/vkd3d/command.c#L10178-L10205) |
| C. Presentation and uncertain | `BlitSwapChain` wraps EID 219322 and writes the image used by the untimed present. Remaining draws, dispatches, copies and clears lack sufficient evidence for A or B. [vkd3d presentation source](https://github.com/HansKristian-Work/vkd3d-proton/blob/30b0eb9/libs/vkd3d/swapchain.c#L2512-L2546) |

**Measured and sourced.** The largest unresolved family is 1,795
`vkCmdCopyBufferToImage2` commands under `CopyBatch`, with
`GlobalBuffer` → `Committed Texture (zeroed)` names. vkd3d uses this
marker to batch D3D12 texture copies. The historical VIctory
`proton-geometry` ref `a112217` emits D3D12 texture copies both when
uploading a host texture from staging (`crates/victory-gpu/src/texture.rs:107–173`)
and when forwarding a title `CopyTextureRegion` call
(`crates/victory-gpu/src/list.rs:572–667`, including source replacement by a
staging buffer at lines 603–615). The resource names establish direction
but do not distinguish these two paths. An earlier private VIctory tree also has
host uploads, snapshots and shadow readback paths. Its existence is
insufficient to attribute events in the earlier Vulkan capture.
[vkd3d batch emission](https://github.com/HansKristian-Work/vkd3d-proton/blob/30b0eb9/libs/vkd3d/command.c#L11555-L11574)
· Later staging source (`<clones>/<private-tree>/crates/victory-gpu/src/texture.rs:871`)
· Later shadow upload (`<clones>/<private-tree>/crates/victory-gpu/src/host.rs:4512`)
· Later readback (`<clones>/<private-tree>/crates/victory-gpu/src/host.rs:4938`)

## Five samples

**Measured.** Milliseconds represent sums of `EventGPUDuration` intervals.
The host fetch wall time includes tool and driver activity during collection.

| Replay | All timed events | A | B | C | Fetch wall s |
|---:|---:|---:|---:|---:|---:|
| 1 | 195.28344 | 69.60788 | 11.46436 | 114.21120 | 1.948 |
| 2 | 194.59884 | 69.75760 | 11.40480 | 113.43644 | 1.837 |
| 3 | 194.52152 | 69.69824 | 11.32588 | 113.49740 | 1.877 |
| 4 | 194.41564 | 69.90508 | 11.25680 | 113.25376 | 1.820 |
| 5 | 194.89656 | 69.76112 | 11.56724 | 113.56820 | 1.873 |
| Median | 194.59884 | 69.75760 | 11.40480 | 113.49740 | 1.873 |
| Max minus min | 0.86780 | 0.29720 | 0.31044 | 0.95744 | 0.128 |

| Class | Draws | Dispatches | Copies | Other timed | Sum range, ms |
|---|---:|---:|---:|---:|---:|
| A | 4,454 | 1,121 | 0 | 0 | 69.60788–69.90508 |
| B | 1 | 5,176 | 0 | 0 | 11.25680–11.56724 |
| C | 620 | 1,122 | 1,819 | 4 | 113.25376–114.21120 |
| All | 5,075 | 7,419 | 1,819 | 4 | 194.41564–195.28344 |

**Measured.** Class A draws alone sum to 36.96412–37.60236 ms. Class A
dispatches sum to 32.30272–32.73412 ms. Class C's three clears and one
presentation blit populate its other timed events column. There is one
additional class C present action with unavailable duration.

| C breakdown | Events | Median ms | Range ms |
|---|---:|---:|---:|
| Unidentified graphics draws | 620 | 7.39912 | 7.39592–7.44956 |
| Unidentified compute dispatches | 1,122 | 9.97620 | 9.80156–10.05508 |
| Buffer-to-image copies | 1,795 | 96.00692 | 95.62744–96.52324 |
| Image-to-buffer copies | 16 | 0.01412 | 0.01356–0.01612 |
| Image-to-image copies | 8 | 0.20388 | 0.20264–0.20944 |
| Unidentified clears | 3 | 0.00852 | 0.00760–0.01540 |
| **All unresolved work** | **3,564** | **113.48548** | **113.24208–114.19960** |
| `BlitSwapChain` | 1 | 0.01168 | 0.01156–0.01192 |

Aggregate medians are calculated from the per-run aggregate. Each column's
range extrema can occur in different runs.

## Ten most expensive class A events

**Measured.** Ranked by median interval. Names come from the FNV map and
scoped shader markers, or a matching bound pipeline. Short descriptions
of the named compute programs follow the mapped names. Only the
1024×1024 mesh pass has a guessed purpose here.

| EID | Mapped shader family or captured label | Apparent work | Median ms | Range ms |
|---:|---|---|---:|---:|
| 208106 | `scattering_transmittance_system_CS_Gather_Classified_2` | Scattering gather, indirect compute | 2.01252 | 1.95064–2.07204 |
| 170321 | `RenderPass`, `[MS b6da28d69a86bf5b]`, `[PS e802b289c0faefc9]` | Depth-only 1024×1024 mesh draw, shadow map is a **guess** | 1.59732 | 1.59660–1.59756 |
| 207630 | `scattering_transmittance_system_CS_Gather_Classified_19` | Scattering gather, indirect compute | 1.31824 | 1.30588–1.32728 |
| 207658 | `scattering_transmittance_system_CS_Gather_Classified_18` | Scattering gather, indirect compute | 1.26240 | 1.24740–1.27164 |
| 208078 | `scattering_transmittance_system_CS_Gather_Classified_3` | Scattering gather, indirect compute | 1.15472 | 1.12356–1.16080 |
| 27394 | `scattering_transmittance_system_CS_SkyRadianceCache` | Sky radiance cache, compute | 1.03656 | 1.03188–1.04168 |
| 217178 | `DepthOfField_CS_MainBlur` | Depth-of-field blur, indirect compute | 0.76636 | 0.76608–0.76776 |
| 27370 | `scattering_transmittance_system_CS_CloudMultiScatteringCache` | Cloud scattering cache, compute | 0.61972 | 0.61828–0.62148 |
| 27384 | `scattering_transmittance_system_CS_CloudMultiScatteringCache` | Cloud scattering cache, compute | 0.61972 | 0.61412–0.62628 |
| 27356 | `scattering_transmittance_system_CS_CloudMultiScatteringCache` | Cloud scattering cache, compute | 0.61924 | 0.61376–0.62108 |

## Resolutions

**Measured.** The main depth attachment is 2560×1440 and 4,638 of the
5,075 draw actions used a 2560×1440 viewport. Square viewports included
1024×1024 (208 draws), 512×512 (113), 2048×2048 (47), and 256×256 (3).
Other viewports included 1280×720 (6), 640×360 (9), 480×270 (1) and
320×180 (11). The present blit reads a 2560×1440 image and targets a
1650×1140 swapchain image in the replay metadata. The live run startup log
records a 3840×2160 swapchain creation request and a 2560×1440
intermediate target selected for presentation. The earlier analysis
identified a 1024×512, ten-mip depth pyramid. These are attachment,
image and viewport dimensions. Dispatch output sizes require separate
resource evidence.
Action metadata (`<scratch>/rdc/actions.csv`)
· Image metadata (`<scratch>/rdc/resources.json`)
· Main depth in the old notes (`<work>/NOTES.md:221`)
· Depth pyramid in the old notes (`<work>/NOTES.md:248`)
· Run 15 target and swapchain (`<work>/poc/game-213753.log:197`)

## What the measurement can show

- **Sourced and inferred from timestamps.** Vulkan work can overlap
  within and across queues, so summed intervals can exceed the elapsed
  span. RenderDoc also substitutes queue-idle waits at queue transitions
  and recorded semaphore waits in its replay path. That can lengthen the
  elapsed span by removing overlap. A gap between events can lengthen
  elapsed replay time while contributing nothing to the sum. Timing
  instrumentation and different overlap can also change measured
  intervals. The net bias of the reported sum against live GPU time
  has no measured direction here.
  [RenderDoc replay queue waits](https://github.com/baldurk/renderdoc/blob/v1.46/renderdoc/driver/vulkan/wrappers/vk_queue_funcs.cpp#L1388-L1420)
  · [RenderDoc timing callbacks](https://github.com/baldurk/renderdoc/blob/v1.46/renderdoc/driver/vulkan/vk_counters.cpp#L782-L812)
- **Sourced and inferred from the method.** The replay has no live game
  CPU work competing with VIctory for time or pacing its submissions.
  Removing CPU-induced starvation can shorten elapsed replay against a
  live frame. The counter totals exclude most such idle time already.
  Changes in GPU clocks, scheduling or memory contention can move the
  individual intervals in either direction. [Live pacing and CPU supply](../knowledge/01-where-the-frame-goes.md)
- **Sourced.** This is one older frame at one spot. Run 15 missed near
  terrain and dropped shaders. Omitted work contributes zero to this
  capture, which can bias observed title work downward relative to a
  complete rendering of the same scene. Run 15 also enabled
  `VICTORY_DEBUG_PS` and selected an intermediate for presentation.
  The historical `proton-geometry` ref `a112217`
  (`crates/victory-gpu/src/pipeline/host.rs:350–370,395–413,443–453,601–618`)
  replaces eligible depth-tested pixel shaders. **Guess.** A simpler
  replacement can reduce shading cost. Differences in outputs and later
  work can move the full-frame difference either way.
  Run 15 missing terrain and dropped work (`<work>/NOTES.md:229`)
  · Dropped shaders (`<work>/NOTES.md:254`)
  · Run 15 debug PS setting (`<work>/poc/game-213753.log:575024`)
- **Sourced and conditional.** The translated shaders can carry extra
  address lookups and fault-reporting writes. If tessera removes such work
  from shaders that execute it, it can lower their GPU cost. The size of
  this effect and the share of shaders that exercise it in this replay
  were unmeasured. [VIctory shader memory and fault slots](02-shader-reuse.md#2-binding-model-the-emitted-dxil-assumes)
  · [Addressing design](../architecture.md#53-from-a-title-address-to-a-gpu-address)
- **Sourced and conditional.** Data read by draws can reside in system
  memory. The capture replay has no measured per-draw residency census.
  System-backed reads can raise the time of bandwidth-limited draws
  compared with the same reads from device-local VRAM. tessera's actual
  memory placement could move results in either direction. The existing
  pool experiments measure the bandwidth difference and a synthetic draw
  comparison. [Memory classes](../architecture.md#52-two-classes-of-page)
  · [Class S versus V draw experiment](../architecture.md#53-from-a-title-address-to-a-gpu-address)

## What this means for the 30 fps bar

**Measured.** On this RX 6800, the draws and compute dispatches attributed
to the title as VIctory issued them summed to **69.60788–69.90508 ms**
per replay. The attributed draws alone summed to **36.96412–37.60236 ms**.
Both ranges exceed the project's roughly 30 ms GPU allowance as sums of
event intervals. The title's elapsed GPU critical path and tessera's
achievable frame rate remain unmeasured. [30 fps target and M3 gate](../roadmap.md#what-success-is)

## Audit note (coordinator, 2026-11-28)

**Measured.** Summing the five saved CSVs gives 195.283, 194.599, 194.522, 194.416 and 194.897 ms over
14,317 events each, as reported.

**Sourced.** RenderDoc v1.46 stamps the start of an event at the top of the pipeline and its end at the
bottom (`renderdoc/driver/vulkan/vk_counters.cpp`, lines 858 to 865). Consecutive draws overlap inside
the GPU, so each interval includes time spent behind its neighbours, and a sum of thousands of them
counts that overlap many times.

So the sums here (37 ms of draws, 70 ms of draws and dispatches attributed to the title) are upper-side
figures for that old frame, not elapsed time, and the saved data holds durations only, so the elapsed
span cannot be rebuilt from it. The capture does not decide the 30 fps question either way. The
measurement that does is one timestamp before the title's draws and one after, in our own replay.
