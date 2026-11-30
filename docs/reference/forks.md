# R0. Five reference trees

Measured with local `git log -1`, `git rev-list --max-parents=0 HEAD`, `git cat-file -t`
and `git merge-base`. Paths in the table are relative to the named clone. Remote names and
heads are from local configuration and refs. The last origin comparison is the one recorded in
[SYSTEMATIC-PLAN.md](../SYSTEMATIC-PLAN.md#22-the-clones-beside-this-repository).
No upstream updates were needed for this comparison.

| Tree | Local revision | Comparison basis |
|---|---|---|
| VIctory | `63bcca43` (main, 2026-11-26) | Upstream baseline, local `origin/main` matches |
| Earlier private VIctory tree | 2026-11-26 | Merge base `ffe310eb`; `git rev-list --left-right --count` gives 479 upstream-only and 575 fork-only commits |
| VIctory-xmem | `5a608345` (main, 2026-11-28) | Local root `3d997853`; upstream tip absent from object database |
| coasting | `e4154cac` (sex, 2026-11-28) | Shares `3d997853` and `ca97da2` with xmem; upstream tip absent from object database |
| victory-linux-nvidia | `d9098375` (linux, 2026-11-28) | Local root `f4504f64`; upstream tip absent from object database |

Sourced by inspection below. Comparisons for the three independent histories are source comparisons against
the upstream baseline, with shared coasting/xmem mechanisms attributed to both where applicable.

| Tree | Theme | Implementation and relevance to tessera |
|---|---|---|
| VIctory | Pipeline and descriptors | `crates/victory-gpu/src/list.rs:1326` and `draw.rs:511` in that crate carry depth bounds to the host. The null-CBV regression test at `descriptor.rs:953` shows why a formerly populated slot must be overwritten with a null. |
| Earlier private VIctory tree | 2D/present | `crates/victory-gpu/src/queue.rs:913` reads the console planes at present; `compose.rs:128` in that crate tracks per-frame sampling descriptors and composites the overlay. This is the primary 2D reference. |
| Earlier private VIctory tree | Pipelines and ordering | `crates/victory-gpu/src/draw.rs:1245` replays recorded state and `draw.rs:3379` resolves table entries. This tree also fixes null blobs in the pipeline library. |
| Earlier private VIctory tree | Copy and descriptor costs | `crates/victory-gpu/src/watch.rs:1287` tracks changed pages. Commits `0dec5dcc`, `cc761bf3`, and `34061929` layer root-CBV reads, parallel guard planning, and descriptor-journal work onto the copy design. |
| VIctory-xmem | Shared memory | `patches/mesa.patch:794` and `:813` export and alias one driver allocation, and `crates/victory-gpu/src/um.rs:678` and `:712` provide pool and alias calls. This is the driver-backed title-memory reference. |
| VIctory-xmem | Descriptor records | `crates/victory-gpu/src/records.rs:205` and `:234` register and resolve inline records. This helps distinguish an absent slot from a live descriptor whose resource must be built. |
| VIctory-xmem | 2D and texture work | `crates/victory-gpu/src/compose.rs:46` holds the plane composer. Local commits `ca97da2` and `9f573f8` add GPU copies, streaming and resource retirement. `docs/research/39` in tessera records the earlier first-screen observation. |
| coasting | Writes known at source | `crates/victory-loader/src/descriptor_sites.rs:126` installs checked store hooks and `crates/victory-gpu/src/port_descriptors.rs:126` and `:166` mark and consume changed slots. The title-build dependency matters to heap staging. |
| coasting | Texture and memory kernels | `crates/victory-gpu/src/texture/card.rs:256`, `texture/stamps.rs:156` and `memory/card.rs:113` in that crate cover GPU detile, change detection and range copies. They are relevant to conversion and memory costs after correct view selection. |
| coasting | Startup and retirement | `crates/victory-gpu/src/pipeline/prepared.rs:151` is the prepared-pipeline path. Commits `6be5cb7`, `98c9226` and `76667f7` address worker stacks, texture retirement and streaming. These are separate from tessera's observed black frame. |
| victory-linux-nvidia | Wine calls and waits | `crates/victory-gpu/src/vquery.rs:34` counts memory queries by site and `timeline/report.rs:371` in that crate reconstructs wait chains. `fence.rs:195` links stores to waiting events. Useful references for attribution and fence semantics. |
| victory-linux-nvidia | Copy overhead | `crates/victory-gpu/src/shadow.rs:3586` uses an atomic pending-work check. Commits `a3511a1` and `8eef713` address unknown-length views and unrelated texture invalidation. Relevant to range sizing and cache invalidation. |
| victory-linux-nvidia | 2D and shader inputs | `crates/victory-gpu/src/queue.rs:1095` accepts an overlay. Commit `bc30a6f` adds UI scaling and `0e184d6` fixes narrow CBV reads. Relevant to smaller outputs and exact constant loads. |
