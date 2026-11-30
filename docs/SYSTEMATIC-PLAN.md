# Plan: from hunting defects to working from references

Written 2026-11-29. The goal is to check interfaces and updated fork references
systematically before fixing defects or proposing architecture changes.

Everything here is a plan. Nothing in it has been done unless it says so.

## 1. Why the method changes

Tessera reuses the old tree's loader, console APIs and shader front end, and **rewrote the GPU layer** (pipelines,
descriptors, draws, present, textures) for Vulkan. On 2026-11-29 six defects were found in that layer, one at a
time, by instrumenting runs: the render-target format order, the missing vertex input, the shim's input-element
byte order, the untranslated topologies, textures converted once, a destroyed image kept in a list
(`docs/STATE.md`, "What changed today"). Each hid the next, so each cost a run. At this
checkpoint the window was still black.

The rule from now on: **before writing or fixing GPU-layer behaviour, check the console interface and how at least
one working fork implements it. Record the expected behaviour and the fork reference (file:line) next to
the code and in the coverage table (section 4). A defect found in a run is a sign that an audit item was missed: fix the audit, not only the defect.**

## 2. The references we have

### 2.1 The console interface

- Check public fork implementations and the project's own measurements. Record the
  public path and revision or the measured run beside each interface finding
  ([repository policy](policy.md)).
- What to check: structure layouts (pipeline subobjects, view descriptions, plane parameters,
  descriptor formats), interface methods and slots, enum values (topologies, view dimensions,
  formats), and the behaviour of console-only calls.

### 2.2 The clones beside this repository

Clone root: `<clones>/`. Checked 2026-11-29 about 13:45 with `git ls-remote origin <branch>` against the local HEAD (a read).
"Differs" means origin's branch head is not the local head: new commits to read.

| Clone | Remote | Local date | Origin |
|---|---|---|---|
| `VIctory` (upstream) | github.com/Marvisak/VIctory | 11-26 | same |
| `VIctory-xmem` | github.com/lobomfz/VIctory-xmem | 11-28 | same |
| `coasting` | codeberg.org/erry/coasting (branch `sex`) | 11-28 | same |
| `victory-linux-nvidia` | github.com/dfmbrollins/victory-linux-nvidia (branch `linux`) | 11-28 | same |
| `victory-memory-stack` | github.com/skornuta/victory-memory-stack | 11-27 | same |
| `cool-fox-8gb` | github.com/miaohaixiang1-netizen/cool-fox-8gb | 11-26 | same |
| `SlaktarnVI-e5b0dc8` | github.com/Slaktarn700/SlaktarnVI | 11-27 | same |
| fxceless's VIctory fork | github.com/fxceless | 11-27 | differs |
| `victory-fork` | github.com/fxceless/victory-fork | 11-27 | differs |
| `victory-fork-Ortomanic` | github.com/Ortomanic/victory-fork (`linux-mix`) | 11-27 | differs |
| `VIctory-Linux-Proton-Wine-7900XT-XTX` | github.com/kroeeee-eeee/... | 11-26 | differs |
| `breakwater-victory-7900xtx` | git.disroot.org/bonaza/... | 11-27 | differs |
| `victory-coolfox-linux`, `-f3e2005` | gitserver.click/developer/victory-coolfox-linux | 11-27 | differs |
| `cool_fox` | github.com/kitotake/cool_fox | 11-26 | differs |
| `Legendary` | github.com/maakiopus/Legendary | 11-28 | differs |
| `nativ64` | github.com/Ybucaille/nativ64 | 11-27 | differs |
| `SlaktarnVI` | github.com/Slaktarn700/SlaktarnVI | 11-27 | differs |
| `TuxBox` | github.com/brcly/TuxBox | 11-26 | differs |
| `victory-proton` | github.com/datingesp-hash/victory-proton | 11-26 | differs |
| `AnyXboxX` | github.com/LooperSalty/AnyXboxX | 11-27 | differs |
| `xcl` | github.com/ivall/xcl | 11-26 | differs |
| `VIctory-7900XTX`, `VIctory-Belobug-AMD`, `VIctory-CGBJ`, `Leonida` | github | 11-23 to 11-26 | not answered in 8 s |

**Pulling.** The user does git writes outside `tessera/` themselves. Ask the user
to pull, or for leave to run `git fetch` (which changes no working tree) and read the new commits with
`git log origin/<branch>` and `git show`, without a checkout. Do not build or run any of these
(`docs/STATE.md`, standing agreements).

What is already known about what each is good for (read on 2026-11-29; `docs/research/39`, and the review of
victory-linux-nvidia in this day's session):

| Topic | Where to read |
|---|---|
| 2D, video and presentation paths | [2D audit](reference/gpu-audit.md) and `victory-fork/crates/victory-gpu/src/` (`draw.rs`, `queue.rs`, `compose.rs`) |
| Title memory shared with the GPU, no copy | `VIctory-xmem/patches/mesa.patch`, `crates/victory-gpu/src/um.rs`, the xmem module of `victory-hle` |
| Descriptor writes marked at the title's own store instructions | `coasting/crates/victory-loader/src/descriptor_sites.rs`, `port_descriptors.rs` |
| Descriptor "records" (views named inline in the slot) | `VIctory-xmem/crates/victory-gpu/src/records.rs`, `descriptor.rs` |
| Wine memory-call costs, per-call-site counters, a frame timeline tool, fence value stores | `victory-linux-nvidia` (`watch.rs`, `vquery.rs`, `fence.rs`), and `<clones>/wine-virtualquery-findings(2).md` |
| GPU-side detile and compare kernels | `coasting/crates/victory-gpu/src/texture/card.rs`, `texture/stamps.rs`, `memory/card.rs` |

The other clones have not been surveyed for tessera. That survey is work item R0.

### 2.3 Our own measurements

`docs/research/` (index in `docs/STATE.md`), `docs/knowledge/` (`02-ruled-out.md` before any test), the external run
notes `<work>/NOTES.md`, and the instruments built on 2026-11-29: the cost line, the stage
line, the draw log, the dry pass dump (`docs/STATE.md`, "How the runs of today were made").

## 3. Work, in streams

Streams R (research) and T (tests) need no game or card run. Stream A (architecture) ends in decisions for the
user. Runs come only at the gates in section 5.

### R: research, read-only

- **R0. Survey of the clones.** For each clone: what it changed against upstream by theme, and one line per theme
  on whether it bears on tessera's GPU layer, memory, or the 2D path. Output: a table in
  `docs/reference/forks.md` (new), with file:line. Start with the five that are known to matter (table above),
  then the ones whose origin differs.
- **R1. The interface contract.** Use public fork implementations and tessera's run
  logs to inventory the calls observed in a boot, the intro, a menu and gameplay.
  Report which phases the logs cover. For each call, record whether the shim handles,
  records or drops it, whether the renderer executes it and how the reference fork
  handles it. Planned output is `docs/reference/api-coverage.md` and a tool that reads
  its run inputs from outside the tree.
- **R2. The structure contract.** For every structure that crosses from the title to the renderer (each pipeline
  subobject, input elements, view descriptions for every view dimension, sampler, plane parameters, clear values,
  copy regions, indirect argument layouts, query descriptions): the console layout, the decoder in tessera
  (`crates/tessera-proto`, `tessera-render/src/pipelines.rs`, `descriptors.rs`, `objects.rs`), the decoder in the
  old tree. Mark equal, differs, missing. The two layout bugs of 2026-11-29 (format array, input elements) were
  of this class.
- **R3. The behaviour audit of the GPU layer**, topic by topic against `victory-gpu` of the old tree (and a fork
  where it is better): descriptor kinds and view kinds (what tessera calls "view kind 5"), lazily written and
  "deferred" descriptor slots, root signatures and root views, pipeline state (blend, sample mask, depth bounds,
  stencil, rasteriser), topologies, vertex input (step rates, formats), texture formats and console layouts,
  copies and resolves, present (planes, source rectangles, colour space, scaling), queries, indirect draws,
  fences and waits, GPU results written back to title memory. For each topic: reference file:line, tessera
  file:line, state (same, different on purpose, different by mistake, missing), and the test that pins it (stream
  T). Output: `docs/reference/gpu-audit.md`. **This replaces defect hunting for the black window**: the live
  intro's open items (`docs/research/37`) should fall out of it.
- **R4. The memory model.** One decision record comparing, with evidence: copy and compare (today), copy with
  writes known at the source, shared pages through the driver (VIctory-xmem's patch), shared pages through
  standard Vulkan external memory, and the pool of `research/31` to `34`. Per option: what it needs from Mesa,
  Wine and the kernel, what it costs per frame by whose measurement, what breaks, what the smallest experiment is.
  Output: an entry in `docs/decisions.md` for the user to decide.

### A: architecture and refactor (proposals first, code after the user agrees)

Each item names the defect of 2026-11-29 that it would have prevented.

- **A1. One definition of every wire structure.** The shim, the recorder and the renderer each encode or decode
  input layouts and subobjects; two disagreed (`c471ebd`). Put every layout in `tessera-proto` as one typed
  definition with an encoder and a decoder, used by all three, with a round-trip test per structure.
- **A2. Structure layouts checked against public references.** Offsets and sizes in one table per structure,
  with a test against the corresponding public layout where available.
- **A3. Ownership of Vulkan objects.** A released image stayed in a refresh list and was used after destruction
  (`bd7e8e4`). One owner per handle, release through one path that every cache subscribes to, and a debug mode
  that poisons released handles.
- **A4. Title memory behind one interface.** `World::stage` is called from seven places with ranges each caller
  computes (`research/38`). One interface that answers "give me these bytes as of this submission" and hides
  whether that is a copy, a tracked page or a shared page, so the memory model of R4 can change without touching
  the callers.
- **A5. Descriptors as their own subsystem** with a stated model of when the title writes them and when the
  renderer reads them (the heap is the largest copy-stage line and is written between submissions of one present).
- **A6. The live thread.** Everything native runs on one thread (`tessera-live`), and the card idles at 4 %. State
  what could move off it (hashing, descriptor decode, pipeline lookups) and what ordering the title requires.
- **A7. Size and shape.** `lists.rs`, `world.rs`, `pipelines.rs` and `live.rs` each do several jobs. Propose a
  module split that follows the audit's topics, so a topic's reference, code and tests sit together.
- **A8. Switches and instruments as first-class.** One registry of environment switches (name, default, what it
  restores, the run that measured it), generated into a document; the cost line, stage line and draw log kept as
  permanent parts with tests.

### T: tests that pin the references

- **T1.** For every structure of R2: a decode test from synthetic bytes (never bytes from the game) for the
  recorder's order and the shim's order.
- **T2.** For every topic of R3: a unit test of the rule (for example the rectangle list's fourth vertex, a view
  kind's Vulkan view type), with the reference cited in the test's name or comment.
- **T3. A replay baseline.** The per-target content measures of card run 8 (`tessera-data/r26-8.txt`: distinct
  and diff for 117 targets) as a baseline file kept outside the tree, and a tool that compares a new run with it
  and prints which targets changed. A change to the renderer is then checked by one card run, not by eye.
- **T4. More recorded frames** for offline work on 2D: the first screen, the intro video, a menu, the map, the
  pause menu. Recording needs game runs: the user's word (`recorder/`, `docs/research/07`).
- **T5.** The dry flow and the pass dump run on the recorded frames as a check that needs no card.

## 4. The coverage table (the single place that says what is done)

`docs/reference/gpu-audit.md`, one row per item of R1 to R3:

`topic | item | Interface contract | fork reference (file:line) | tessera (file:line) | state | test | measured in`

A GPU-layer change is not finished until its row exists and names a test. `docs/PROGRESS.md`'s bars for picture
and playback should be recomputed from this table once it exists.

## 5. Order and gates

1. R0 (the five known clones), R2 and R3 for the 2D path only, T1 and T2 for what they find. No runs.
   **Gate 1 (user's word): one 60 s live run. Wrong if the first screen is still black and the audit names no
   remaining difference.**
2. A1 and A3 as code (small, mechanical, covered by tests). R1. T3.
3. R4 and A4, A5 as proposals. **Gate 2: the user chooses the memory model.**
4. The chosen memory model, behind A4's interface. **Gate 3: a live run against the numbers of
   `docs/research/38` (gameplay 236 to 637 ms a present).**
5. The rest of R3 (beyond 2D), A6, A7, A8, T4.

## 6. Rules for this work

- The standing agreements of `docs/STATE.md` hold: no game or card run without the user's word; other forks are
  read, not built or run; every claim measured, sourced or a guess.
- Cite the public implementation or measured run in the code comment where a console rule is implemented.
- A refactor lands only with tests that pass before and after, one topic per commit.
- When a run finds a defect, add the audit row it belonged to, and look for its siblings before fixing only it.
