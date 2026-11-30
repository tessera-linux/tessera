# 40. Dropped draws: `no_mesh_shader` and `indirect_topology` (2026-11-29, live run 20, read-only)

Log `poc/runlive20-tessera-183141.log` (outside the tree). Read only: no build, no run, no commit. Every claim
below is labelled measured (with the command), code (this repository, file:line) or sourced (a fork,
file:line); guesses say so.

## The facts (measured, `rtk proxy grep -h 'tessera-drops' <log>`)

Eight `tessera-drops:` lines in the run; two cover the world:

- at_present=961 (presents 901 to 960, entering the world): issued 146,768, dropped 16,974; graphics
  14,185 — `pipeline_unready` 2,998, `no_mesh_shader` 8,563, `indirect_topology` 2,570,
  `no_render_target` 54; compute 2,789 (`pipeline_unready` 2,751, `pipeline_unresolved` 38).
- at_present=1021 (presents 961 to 1020, the settled world): issued 843,473, dropped 16,032; graphics
  16,001 — `indirect_topology` 15,420, `no_render_target` 360, `pipeline_unready` 217, `no_mesh_shader` 4.

Also measured in the same log: pipelines built went from (30, 32) at present 900 to (1,997, 2,327) at
present 1,020, so the world's pipelines were built across exactly those two periods (the
`tessera-live: present` lines); 2,174 `tessera: indirect GPU clamp:` lines; no `tessera-draw:` lines (no
draw log); the first drop reasons (presents 1 to 3) hold one string, "pipeline: the pipeline is not built
yet" (`rtk proxy grep -h 'first drop reasons' <log>`).

## 1. `no_mesh_shader`: the exact condition

Two call sites share one key (code, `drops.rs:56`).

**Direct `DispatchMesh` (and `DispatchMeshX` without an indirect address), `lists.rs:1737-1744`.**
`dispatch_mesh` calls `prepare(true)` first; `prepare` resolves the pipeline and drops any resolve error
as `pipeline_unready` or `pipeline_failed` (code, `lists.rs:1210-1219`). So line 1742 is reached only with
a pipeline that resolved `Ok` and is a bound graphics pipeline, and the condition is exactly
`built.mesh == false` (code, `lists.rs:1753-1755`): the record's shader list holds no stage 24 (MS), so
the pipeline was built as a vertex pipeline (code, `pipelines.rs:794` `mesh = by_stage.contains_key(&MS)`,
`:846` a non-mesh graphics pipeline requires a VS). **Not a pipeline wait** (a wait drops earlier under
another key) and **not a translator refusal**: the build refuses only GS, HS and DS (code,
`pipelines.rs:784-788`), and an MS that fails to compile fails the whole build, which `prepare` would drop
as `pipeline_failed`. The mesh shader is **missing in the record**. The record path preserves MS at every
step (code: the stream parse sizes kinds 23 and 24 and stores their bytecode, shim `pipelines.rs:409-430`;
only a zero-size bytecode is skipped, `:23-33`; the live link turns stage subobjects into hash refs,
`live.rs:787-807`), so an absent MS means the title's stream itself carried none. The plain graphics call
has no mesh slot at all, but this title makes no pipeline through it (code comment citing research/07, shim
`pipelines.rs:132-135`).

**Indirect mesh (`ExecuteIndirect` whose signature argument is type 10), `lists.rs:1818-1821`.** This check
runs *before* any `prepare`, and `mesh_pipeline()` is `resolve_pipeline(..).is_ok_and(|b| b.mesh)`: `NotReady`
(not yet built — a pipeline wait), `Failed`, `Unknown` and built-without-MS **all** count as `no_mesh_shader`
here. In live mode a not-ready variant returns an `Err` that is not cached and is retried on the next
recording, because live never waits (code, `lists.rs:1156-1177`; `TESSERA_LIVE_BLOCK_PIPELINES=1` is the
only way it waits, `live.rs:124`).

**Which of the two made the 8,563 (guess).** The log cannot separate the sites: one key, and the free-text
reasons print only for presents 1 to 3 (code, `live.rs:1159-1161`), before the world. Guess: most were the
indirect site's wait. Evidence, measured: the spike sits in the period the world's pipelines were first
built, it collapses to 4 in the settled period while that period still issues 843,473 commands and the
indirect clamp passes continue, and a record that genuinely lacks MS would drop every period the way
`indirect_topology` does (2,570 then 15,420). Not proof: the title could also stop dispatching mesh after
loading. One counter would settle it (and question 1's cause with it): count the drop per site, or split
`Err` from `mesh == false` at `lists.rs:1818`.

## 2. `indirect_topology`: which topologies

The drop fires only for `Kind::Draw` / `Kind::DrawIndexed` when `rewrite_of(self.ia) != None` (code,
`lists.rs:1809-1813`), and only three values rewrite (code, `primitive.rs:58-65`): **17 rectangle list,
18 line loop, 19 quad list**. Topologies 6 (triangle fan) and 20 (quad strip) are drawn unrewritten and
never hit this key.

**Can the log tell which of the three? No.** The period line prints one `indirect_topology` pair (code,
`drops.rs:111`, `:193-198`); the reason string names the number (code, `lists.rs:1811`) but reasons print
only for presents 1 to 3 (`live.rs:1159-1161`); the run had no draw log (measured above). **The one counter
that would tell:** the `indirect_topology` count split by the bound topology value (17, 18, 19) at
`lists.rs:1811`, one counter per value, in the `tessera-drops:` line.

## 3. The forks (sourced, read only; `victory-linux-nvidia`; `VIctory-xmem` and `coasting` hold the same lines where cited)

**(a) Mesh pipelines.** The fork reads subobject 24 as "mesh" and 23 as "amplification" — "the console
numbers amplification and mesh shaders 23 and 24 (PC: 24 and 25)" (`crates/victory-gpu/src/pipeline.rs:723-748`).
It builds the host PSO with the mesh stage as `D3D12_SHADER_VISIBILITY_MESH` and refuses mesh only when the
host device reports no mesh shader tier or no shader model 6.6 (`crates/victory-gpu/src/pipeline/host.rs:529-544`;
the tier query, `crates/victory-gpu/src/host.rs:4322-4353`). A direct mesh dispatch is issued straight
through `ID3D12GraphicsCommandList6::DispatchMesh` with no check that the bound pipeline is a mesh pipeline,
the count cut at 65,535, or handed to a "launch" stage as a root constant (`crates/victory-gpu/src/draw.rs:3953-3996`).
An *indirect* mesh (kind 10) is gated the other way: the fork requires the bound host pipeline to be a mesh
pipeline and drops otherwise ("pipeline mismatch", `draw.rs:4823-4837`; `VIctory-xmem` `draw.rs:5148`,
`coasting` `draw.rs:5174`), passes the console kind 10 to the host as `D3D12_INDIRECT_ARGUMENT_TYPE` 10
(`draw.rs:5110-5143`) and issues `ExecuteIndirect` over a clamped scratch copy (`VIctory-xmem`
`draw.rs:5321-5330`); a single record with no count can instead be read by the shader itself through the
launch stage (`draw.rs:4864-4897`). None of the three forks has a tessera-style no-mesh-shader drop on the
direct path.

**(b) Indirect draws with topologies 17 to 19.** The fork maps every console topology to a host triangle
list at `IASetPrimitiveTopology` time: 17, 18, 19, 6 and 20 all become triangle list, with a once-only
"console topology drawn as a triangle list" warning (`crates/victory-gpu/src/draw.rs:1156-1172`). An
indirect draw with topology 18 or 19 therefore runs with the title's own arguments as a plain triangle
list — no drop, and quad corners come out wrong. Topology 17 is special: a pipeline made for rectangles
gets a **generated geometry stage** (`victory_shader::emit::rect_list_gs`, built from the vertex shader's
DXIL, `crates/victory-gpu/src/pipeline/host.rs:857-869`; if the host refuses it the pipeline is retried
without it, `:930-938`) that completes each rectangle from the three vertices the vertex shader made, "for
direct, indexed and indirect draws alike" (`crates/victory-gpu/src/primitive.rs:15-19`), so the indirect
arguments stay the title's — "they cannot be expanded on the CPU, which does not know their count"
(`draw.rs:4808-4812`). Without that stage, an indirect rectangle with no per-vertex inputs draws its first
triangle only, and one with vertex inputs is dropped (`draw.rs:4813-4826`); direct rectangles are
CPU-expanded into scratch vertex buffers (`draw.rs:4546-4641`), indexed rectangles only run with the
geometry stage (`draw.rs:4655-4660`).

## 4. The smallest change, and what would prove it wrong (not written)

**`no_mesh_shader`.** If the drops are the wait (the guess above), the smallest change is at
`lists.rs:1818`: resolve the way `prepare` does — an `Err` drops as `pipeline_unready` (not cached, retried
on the next recording, `lists.rs:1156-1177`), and only a resolved pipeline without MS keeps this key. The
work then issues as soon as the build completes; to draw on the first frame instead, block for the build
(the path exists, `lists.rs:1178`, `live.rs:124`). Proved wrong by: a settled period still counting
thousands of `no_mesh_shader` (the records really lack MS); or the world's issued draws not rising and
geometry going missing after the change (those dispatches were never meant to run). If the records do lack
MS, no renderer change can issue them — the recording side must find why, proved wrong by a stream dump
that shows an MS subobject present.

**`indirect_topology`.** `indirect_cpu` already reads each record and knows its vertex count, but the drop
at `lists.rs:1809` fires before the CPU path is chosen, and `indirect_cpu` issues plain `cmd_draw` /
`cmd_draw_indexed` with no rewrite (code, `lists.rs:1876-1877`). Smallest change that draws correctly: let
`Kind::Draw` / `DrawIndexed` with a rewritten topology take the CPU path and route each record through the
direct draws' rewrite (`rewrite_draw`, `lists.rs:1027-1134`) — the shortcut comment at `lists.rs:1810`
("the rewrite needs the vertex or index count on the CPU") no longer holds there, because the record was
just read. This reaches only CPU-path commands: no count buffer, `max <= 64`, arguments not GPU-written
(code, `lists.rs:1824`; `indirect.rs:51`). Proved wrong by: the drop staying near 15,000 a period (the
world's records are GPU-written — the clamp lines and the fork's comments on GPU-driven passes suggest so);
or a picture with wrong or missing geometry (quads drawn as triangle soup). The smaller change still is to
drop the check and draw unrewritten, as the fork does for 18 and 19: it stops the drop at once but draws
wrong corners by design. For GPU-written records, the fork's rectangle geometry stage is the known-correct
route and is not small.
