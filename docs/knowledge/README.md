# Knowledge base distilled from the old emulator's measurements

These documents distil about 1,550 lines of measurement notes from the old emulator (VIctory and its forks, run under Wine/Proton, 2026-11-23 to 2026-11-28) so a reader who never saw them can make design decisions for tessera. They contain no game data and no text from the console SDK. Where the title's binary is mentioned, only offsets and counts are given.

The main source is the external `<work>/NOTES.md`. Other external sources include local measurement notes, the udmabuf tests under `<work>/tools/udmabuf-test/`, and a fork author’s results from a different PC. These files and the original captures are outside the checkout. Links in the index lead to the checked-in summaries.

## Index

| File | What it holds |
|---|---|
| `01-where-the-frame-goes.md` | The measured anatomy of a frame in the old design: stages, counts per frame, which thread paces it, how frame time moved across runs. |
| `02-ruled-out.md` | Every experiment that did not help or was refuted, with the run and what it rules out for a new design. |
| `03-wine-and-driver-facts.md` | Wine, vkd3d-proton, RADV/amdgpu and kernel facts: protection costs, write tracking, udmabuf and export tests with all numbers, the Wine server request for exported handles, limits. |
| `04-the-title.md` | What is known about how the title uses the console: executable properties, device methods, pipeline loader, sample mask, memory use, counts per frame. |
| `05-open-questions.md` | What is unmeasured and matters, each with the test that settles it. |

## Conventions
- Run numbers are the project's (run 1 to 60). Letter runs (N, O, P, Q, R, S, T, U, V) are the 2026-11-25 runs before numbering started; they appear with their dates.
- "NOTES.md L123" means line 123 of the 2026-11-28 snapshot.
- **measured** = done on this machine (GPU: driver name "AMD Radeon RX 6800 (RADV NAVI21)", 16 GB; the notes call it an RX 6800 XT and the model is not settled, see doc 01; Ryzen 5 5600X, Wine 11.20, kernel 7.2.15); **sourced** = from a URL or document in the notes, not re-checked; **guess** = labelled so in the notes and kept so.
- Numbers from runs on other PCs (the 7900XTX author, AnyXboxX) are marked and are not ours.
- Scenes differ between runs. Compare only at equal draws a frame. Same-run A/B (phases of 20 s alternating) was the reliable method; phase noise was about 6 ms.

## Glossary

- **Title**: the Xbox Series game, run as native x86-64 code in our process.
- **Draws a frame**: the number of draws replayed per frame; the measure of scene load. Boat scene about 3,900; mission-1 checkpoint about 5,800.
- **The lane** (thread `victory-submit`): the single thread that prepares and sends submissions to the host GPU. It paces the frame. Its idle time was 0.00 ms a frame in runs 49 and 51 and 2.00 ms in 6.6 waits in run 57 (log line "the lane per frame", 2026-11-27 18:20:14), so "never idle" holds for those two runs and is nearly true for the third.
- **Card**: the host GPU. "Card memory" is its video memory. "Card buffers" are title buffers kept in video memory; the switch VICTORY_CARD_BUFFERS_MIN_MB=1 puts buffers of 1 MiB and up there (run 53: frame 115 to 99 ms).
- **Title memory**: the title's own address space. "Host copy" or "shadow copy": the emulator's copy of a title range that the card reads.
- **Refresh**: re-copying changed title memory into the host copy before a submission. "Refresh flush" is the lane's stage doing it.
- **Snapshot / compare / hash**: copies and checksums of GPU-visible memory used to find what shaders wrote.
- **Copy-back**: copying GPU-written data back into title memory so the CPU (and later uploads) see it.
- **Guard**: a block of 64 KiB made read-only so the title's first write faults and is noticed. "Opening a block" is the fault handler making it writable again. "Guards' lock" is the lock they share.
- **Store beside the guards**: the handler decodes the faulting store, applies it and notes it without opening the block (STORE_BESIDE).
- **Write watch**: Windows' MEM_WRITE_WATCH (GetWriteWatch), reimplemented by Wine; "asking" it is a query. Page granularity is 4 KiB.
- **xmem**: the emulator's HLE module for the console's physical-page calls (map, unmap, alias). **Physical pages**: the console's pool of 64 KiB physical pages that the title maps at virtual addresses, sometimes twice (aliasing). **Placeholder**: a Windows reserved region type that xmem swaps views into and out of.
- **Remap**: one map or unmap by the title. "Remap storm" or "burst": hundreds to thousands in a frame (cutscene transitions).
- **Indexed wineserver**: our patch of Wine 11.20's server giving a tree of views instead of a list.
- **Port N** (ports 1, 2, 5, 6, 7 ...): numbered experimental changes in the fork line, named by number in launchers. Port 1 opens the title's private pages as an in-place heap under Wine (kroeeee fork, run 59). The descriptor port patches the title's descriptor record stores and logs a per-frame line as port 7 (run 43). Port 6 is mentioned only as a mode some tests do not support together with kernel watch. The notes give no complete definition of ports 2, 5 and 6; they are in the fork's own code.
- **A/B phase** (VICTORY_AB=seconds,SWITCH): alternates a switch on and off every N seconds in one run.
- **Unified memory**: CPU and GPU share one address space on the console; the whole cost in the old design is emulating that with separate copies.
- **Lazy copy-back**: copying back only when the CPU touches the range; designed, never built (doc 02, B2).
- **In place / in-place views**: giving the host GPU the title's own memory without copies (doc 02, A1-A2).
- **udmabuf**: a Linux device that turns memfd pages into a dma-buf. **dma-buf**: a kernel buffer handle shareable between drivers and mappable by mmap. **Exported memory**: memory the Vulkan driver allocates and gives out as a dma-buf (doc 03, 3.2).
- **vkd3d-proton / dxil-spirv**: the Direct3D 12 implementation on Vulkan used by Proton and its DXIL-to-SPIR-V converter. **Translator**: VIctory's console-shader front end that writes DXIL.
- **PSO**: pipeline state object. "Precompiled-pipeline loader": the title's boot-time deserialising of shipped pipelines (doc 04 section 3).
- **Census**: static count (title code or shader programs) made without running the game.
- **Checkpoint spot**: the saved mission-1 checkpoint used as the baseline scene.
- **Frame line / frame times line**: the emulator's own log lines with per-frame stage timings, every 5 s.
- **Fault book**: a diagnostics recording of block-opening faults by instruction address (run 54).
