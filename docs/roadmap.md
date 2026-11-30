# Roadmap

Each milestone ends in something that runs and a number or a picture. A milestone is done when its
"done when" line is true on this machine, shown by a command and its output.

Sizes are guesses in working sessions, not promises.

## What success is

The user's bar, stated 2026-11-28: **30 frames a second in play, as the console does natively.** Not 60.

That is 33 ms a frame for everything: the title's own drawing on the card, plus whatever the CPU side
costs on the pacing path. The M3 gate reads against this bar: if the title's draws alone take more than
about 30 ms of GPU time on this card, the bar is out of reach here and the user decides what to do.

## M0. Ground (done 2026-11-28)

- Repository, architecture, decisions, knowledge base from the old notes.
- Experiments: driver memory in pieces (native, in Wine), Rust unix library, placed maps, Wayland
  swapchain.

## M1. The pool

`tessera-pool`: allocations in two classes, the page table, map and unmap of pieces, aliases.

- Experiments that decide its shape: a sparse buffer mirroring an address range
  (`experiments/sparse-mirror`), and the pool at the title's size (`experiments/pool-scale`).
- Tests run natively; one test runs inside Wine through `tessera-native`.
- **Done when:** the pool crate's tests pass at 10 GiB built from allocations of at most 4 GiB, and a
  draw reads a vertex buffer that spans scattered pages through the sparse mirror (architecture 5.3;
  copies and a compute read are already measured, a draw is not).
- Guess: 2 to 3 sessions.
- **State, 2026-11-28:** done as written (`crates/tessera-pool`: chunks, page table, mirror, draw and
  scale tests; Wine tests in `crates/tessera-native/tests/wine`). Left open by it: binds for bursts of
  mappings on a queue of their own, and the pool beside a running game.

## M2. The trace

The console-level recording format in `tessera-proto`, the recorder as a diagnostics-only patch to a
full copy of VIctory kept outside the workspace, `tessera-trace` to inspect a file.

- Needs one game run by the user, with a diagnostics build made outside a play session, to capture
  about three heavy frames at the checkpoint spot.
- The recorder also logs the sample-mask values.
- The census of which allocations the CPU reads (needed before any page goes to class V) is a separate
  piece: VIctory's guards see writes only, so it needs its own mechanism (no-access protection on
  sampled pages, or the kernel's page-idle tracking). Not designed yet.
- Trace size is unknown. VIctory's own recorder, a different one, wrote 9 GB for one frame by its own
  doc. A console-level trace holds the pool once plus changes; estimate it before the run.
- **Done when:** `tessera-trace check` accepts a captured trace and prints its counts (calls by kind,
  draws, bytes of memory, shaders, mappings).
- Guess: 3 to 4 sessions and one run.
- **State, 2026-11-28:** format, tools and recorder exist; the recorder is built
  (`<work>/target-recorder`) and has never been run. The capture run is next
  (`recorder/README.md`). The read census was left out: it is unsafe inside VIctory (file reads into a
  no-access page fail silently; its own guards fight the protection).

## M3. The replay renderer (the go/no-go gate)

`tessera-render` and `tessera-replay`: rebuild the pool from the trace, translate lists, descriptors
through the descriptor buffer, shaders through `tessera-shaders`, textures converted on the CPU, an
image written out.

- **Done when:** the replayed frame is recognisably the recorded scene (the user judges the image), and
  the replay reports, per frame: GPU time of the title's draws alone, CPU time on the pacing path, and
  CPU time over all threads split by stage (list translation, descriptors, textures, pipelines).
- **Gate.** Three questions, answered from those numbers at about 5,850 draws:
  1. *Is the card the limit?* If the title's draws alone take 40 ms or more of GPU time here, the
     ceiling on this card is about 25 frames a second whatever the CPU side does. Then decide whether
     that is worth the rest, before building it.
  2. *Is the CPU path clearly cheaper per call?* VIctory spent 430 to 560 ms over all threads on about
     50,000 calls, 312 ms on descriptor tables and 35 to 46 ms on heap records. The replay has no title
     threads competing for the 6 cores, so compare CPU time, not wall time, and repeat the replay under
     a load of about 3 CPU-seconds a second (what the title's own threads use).
  3. *Does class S hurt draws?* Run the frame with vertex and index data in S and again in V.
  No frame-time number is promised before these are measured. For scale: a Windows PC with a faster
  card ran this engine line at about 37 ms.
- Texture conversion on the CPU is counted, not hidden: it was 23 to 26 ms over all threads in VIctory.
- Guess: 6 to 10 sessions. This is the first point where the design has a real number.
- **State, 2026-11-28:** the replay machinery exists and draws four synthetic scenes pixel-exact,
  with timing by stage. On a synthetic frame of 48,034 calls the CPU path costs 9.3 ms over all threads
  against VIctory's 430 to 560 ms for about as many calls. That answers gate question 2 for bookkeeping
  only. Questions 1 and 3 need a real trace. Not yet in the replay: mesh pipelines (most of the
  title's draws), indirect draws, texture copies, sampler and typed-buffer views.
- **Gate decision, 2026-11-30 (approved by the user).** Question 1 fired at the title's default size: frame 1's
  GPU time in replay is 72-74 ms warm or cold (class S, 2560x1440 render, r33) and 44-46 ms live at the spot
  (live35). At the title's 1080p output mode (1280x720 render, guess from its 2/3 scale) the spot's live GPU time
  is 32.1-32.2 ms at matched draws (live36), under the 40 ms line and at the 33 ms budget. The user accepts 720p
  at 30 fps as a win, so work continues with `VICTORY_OUTPUT=1920x1080` as the standard setting. **Wrong if:** the
  GPU time at 1080p output rises past 33 ms once the world is lit correctly (lighting adds work).

## M4. The game on tessera

Vendored loader and console APIs, `tessera-shim` with the object tables and memory calls,
`tessera-native` as the unix library, presentation to the Wine window.

- **Done when:** the title reaches its first presented frame, then the checkpoint spot.
- Guess: 8 to 15 sessions.

## M5. Correctness

The long tail: textures that change, images the CPU reads, the sample mask, indirect draws, the
ray-tracing structure builder, the untranslated and mistranslated shaders, frame pacing.

- Worked from the user's reports of what looks wrong, each reduced to a trace when possible.
- No size given. This is most of the effort.

## M6. Speed

GPU texture conversion, class V for write-only allocations, shader-side descriptor lookup, pipelines
compiled ahead from the precompiled-pipeline list the title loads at boot.

## What is not planned

Windows; other titles (nothing prevents them, nothing is done for them); a SPIR-V emitter in the
translator before M3 says the DXIL detour costs.
