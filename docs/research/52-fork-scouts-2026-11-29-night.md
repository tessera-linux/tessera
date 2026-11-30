# 52. Fork scouts, 2026-11-29 night: what xmem and the other clones do that tessera lacks

Eleven read-only agents ran on 2026-11-29 from about 23:20. Nothing was built and no fork was run; the
only GPU-free run was the dry replay of research/53. VIctory-xmem was fast-forwarded `2773fdf` → `0989c16`
(one commit, "crash fix", 6 files) with `git pull --ff-only`. **No release and no tag exist** (`gh release
list`, `git tag`: empty), so tessera stays the line of work.

Labels: **measured** (command or log line), **sourced** (file:line; xmem at `0989c16`), **guess**.
`[checked]` means Claude re-read the cited line after the agent. Line numbers in research/49-51 for xmem
are from older commits.

This file covers the forks. Tessera's own faults, GPU time and the plan are in research/53.

## 1. Submission, fences and read-backs (xmem)

- **xmem's flights** (sourced, `host.rs` ~2356-2447 and 3610-3700). It submits and signals without
  waiting. A relay thread then lands, in order: the read-backs, `card_done`, the bottom-of-pipe writes,
  the signals.
  - It waits only at settle points:
    - a synchronous submission;
    - the next submission reading a range an in-flight shader may write;
    - an unmet memory wait;
    - the title blocking on a fence with no event;
    - 256 lists in flight (`LATE_MOST`, `host.rs:2212` [checked]);
    - a sweep every 1.5 s.
  - The present is a flight of its own (`host.rs` 7409-7440).
  - tessera waits after every submission (`submit.rs:611` [checked]).
  - Caveat on record: run O (ruled-out B3) moved the wait to the present and gained nothing.
- **Joining.** Adjacent parts are joined into one host submit, `JOINS=(8,48)` (`host.rs:2753` [checked]).
  The fork's own comment gives 0.6-3 ms a frame (their machine).
- **Probe ring for exposure** (sourced).
  - xmem finds the exposure pipeline by the shader's name in its container (`lightprobe.rs:54`).
  - It keeps a ring of `RING=64` records, read `LAG=16` later (`lightprobe.rs:96-98` [checked]).
  - A Vulkan port needs no shader: two 16-byte image-to-buffer copies after the draw.
  - Related: a "walls trace" logs each 1-row landing with its floats (`host.rs` 3267-3284).
- **Queries.**
  - xmem writes synthetic `ResolveQueryData` results (sourced): occlusion `1<<20` (`list.rs:1559`
    [checked]), binary occlusion 1, timestamps from the CPU clock, pipeline statistics 0.
  - tessera counts queries as not done (`lists.rs:17` [checked]), so the result buffers are never written.
  - Guess: a zero occlusion count could make the title cull what it tests.
- **Water-texture read-back.** xmem reads four shader-written water textures back into title memory
  (`texback.rs`); its notes say boats sink without it. tessera has no equivalent (grep for `texback` and
  `water` was empty [checked]).
- **Pacing** (sourced).
  - `frame.rs` ticks every 10 ms by default (`frame.rs:40` [checked]); `frame_rate.rs` lifts the title's
    30 limit.
  - **README's 44 fps is with the 30 limit off.**
  - A present waits only for the previous present to be sent (`FRAMES_MOST=1`). Then `Present(0,0)`,
    2 buffers, no vsync.

## 2. Shared memory and binds (xmem)

- **The Mesa patch.**
  - It adds `VkMemoryAliasInfoRADV` (sType 1000999001) to the `vkMapMemory2` chain.
  - It exports the buffer object as a dma-buf and maps it with `mmap(MAP_FIXED)` at the title address.
  - It keeps two trees: `aliases` (what the title mapped) and `shown` (what is in the GPU address space).
  - A host-pointer import inside the window returns a virtual buffer object in one arena.
  - Pages are written with `REPLACE` address-space operations; unmapped pages point at a zero buffer
    object.
  - Every aliased buffer object is in every submission's buffer list.
  - `keep` is hard-coded on (`mesa.patch:261` [checked]). The agent found no reader of
    `RADV_VUM_MIRROR_ARENA` (not re-checked), which would mean research/39 run A's
    `RADV_VUM_MIRROR_ARENA=0` changed nothing.
- **GPU binds are in effect eager per chunk** (patch ~L882, ~L1190). The steady cost is bitmap tests: no
  syscall and no queue bind. tessera's shared mirror is lazy (`mirror.rs:52`, `lazy: true` [checked]): it
  binds only ranges named by draws and descriptors.
  - Guess for the pool's black world: pages reached only through pointers stored in buffers read as zero.
    It is weak, because the copy path names ranges the same way.
- **Memory type.** xmem requires RAM of exactly `HOST_VISIBLE|HOST_COHERENT|HOST_CACHED` (`um.rs:552`
  [checked]) and flushes nothing. tessera's class S asks for `HOST_VISIBLE|HOST_CACHED`, with no coherent
  requirement and no invalidate (`tessera-pool/src/lib.rs:406-411` [checked]). Log the chosen type's flags
  to settle it.
- **`RADV_LAZY_L2_WRITEBACK`** (in the patch, `mesa.patch:14` [checked], default on). On GFX10+ it skips
  the L2 cache invalidate for a buffer source and writes L2 back only when needed. It may bear on fence and
  GPU time. Trying it means loading the fork's Mesa build: the user's call.
- **Lock-free bind table.** xmem uses a flat atomic page table and a `WANT` bitmap (`um/lazy.rs:166-184`).
  tessera uses a `HashMap` (`mirror.rs:119` [checked]) behind a `Mutex`. `Mirror::ensure` plus
  `ensure_locked` were 10 % of `tessera-live` in live26.
- **Also seen.** A prefault thread for new pool windows (`lazy.rs:738`). The Wine patch is the view
  rbtree, which tessera already has (`VICTORY_WINE_VIEW_INDEX=1`).

## 3. Descriptors (xmem)

- **What the copy stage costs now** (measured, `poc/runlive27-tessera-205922.log` line 6837, present 961,
  60 presents [checked]):

  | Site | ms per 60 presents | ms a present |
  |---|---:|---:|
  | `desc_buffer` | 4,381.5 | 73 |
  | `root_srv` | 3,716.1 | 62 |
  | `desc_heap` | 200.9 | 3.3 |

  - `desc_heap` was 169 ms a present in run 8. It fell when `TESSERA_DESC_READ=reach` became the default.
    One scout ranked descriptor-store marks first using the run 8 figure: **retracted**, the marks now
    target about 3 ms.
  - Line 6835: `ensure_n=7,637,282` per 60 presents (about 127,000 a present), `desc_keys=0` (dedup off).
- **How xmem knows what changed.** There is no heap re-read. Four layers:
  1. the patched title stores mark slots;
  2. the HLE's `CreateView` and `CopyDescriptors` mark slots (an equal copy is skipped);
  3. a sync thread runs every 4 ms, plus an 8,192-slot rotating audit;
  4. each draw reads only the descriptors the shader names, straight from title memory, deduplicated by
     key.
  - There is one host descriptor per distinct key (`Canon::slot`, `records.rs:508`).
  - Shaders look records up in a key-checked cuckoo table (`lower.rs:8975`, `records.rs:236-335`).
- **The patch windows match our exe** (measured by the agent with a PE byte compare: 9 of 9). This answers
  STATE's open question; the descriptor-store-marks port would work on our dump.
- **`0989c16`.**
  - It removes `put_record_view`, which wrote corrected slots into title memory from the recording
    threads.
  - Shaders now key-check every record.
  - The crash it fixes is not stated.
  - tessera is not exposed: its shaders do not read records.
- **Root SRV with no length.** xmem takes the reach, up to 1 GiB. It is cheap there only because memory is
  shared. **So xmem's answer to `desc_buffer` and `root_srv` is the shared pool.**

## 4. Speed commits `9f573f8` and `ca97da2`

- At `0989c16` every `VICTORY_*` switch is baked in or deleted. `2773fdf` deleted the copy machinery
  (`shadow.rs` -4,800 lines, `host.rs` -7,260), so the copy-era items (GPU texture copies, card stamps)
  are gone.
- **Already in tessera:** view shapes (`tessera-shim/src/view_inline.rs`), the wineserver view index,
  texture heap reuse.
- **Worth taking:**
  - helper-thread pools for view and record work (`jobs.rs:146-185`);
  - a persistent `VkPipelineCache` (tessera passes null, `pipelines.rs:835` and `pipelines.rs:992`
    [checked]).
- **Not worth taking:** mimalloc. The upper bound measured from `perf-live.data` is libc 4.55 % of all
  samples.
- The vendored descriptor-store patch is off: `vendor/victory-gpu-facade/src/port_descriptors.rs:5`,
  `on()` is false [checked]. It also lacks the two `memcpy` hooks (count 0 [checked]).

## 5. Picture faults (xmem, upstream VIctory, an earlier private VIctory tree)

- **Tiled lighting.**
  - Measured: live28 `tessera-drops` at present 1,201 has `indirect_topology_17=15420` over 60 presents,
    257 a present [checked].
  - xmem's comment at `draw.rs:5158` [checked]: "the title's tiled lighting, 256 indirect draws a frame",
    completed by the pipeline's own geometry stage.
  - tessera drops them at `lists.rs:1908-1914` [checked].
- **Material depth.**
  - Upstream `98c654b` [checked]: material passes write a class number into the 16-bit depth image
    (formats 118-120) through UAVs. The tiled-lighting draws then test EQUAL against
    `index × 0x37800080`. With the depth wrong, "every tiled-lighting draw failed its depth test on every
    pixel".
  - tessera has the format half: 118-120 map to `D32_SFLOAT_S8_UINT` (`objects.rs:110` [checked]).
  - It lacks the depth twin: a depth image never gets `STORAGE` (`objects.rs:584`, `!is_depth`
    [checked]), so the UAV is refused and the writes are dropped. That is 385 such slots in frame 1
    (research/10:147).
  - The twin is commit `13bbd6f`.
- **Rectangle corner** (upstream `8ff7913` [checked]). The tiled lighting's vertex shader puts the right
  angle at v0. tessera always assumes v1: `v3 = v0 + v2 - v1` (`primitive.rs:133-136` [checked]). The rule
  is "the corner opposite the longest side". nativ64 has it as a geometry shader (`rect.rs:27`, `:71`).
- **These fixes are in our own old tree.** An earlier private VIctory tree that drew a lit world has `98c654b`,
  `13bbd6f`, `61bfc77`, `5cb63d8`, `219878a`, `136e39d`, `82ca134`, `d1c412c`, `7130d52`, `f3ba713` and
  `1ad6e67` (`git cat-file -e`; `98c654b` [checked]).
- **Placed views.** Four differences from the fork:
  - `alias_matches` has no mip check (`objects.rs:721-734`);
  - tessera resolves an alias once, when the descriptor is written, and the fork at each draw;
  - the placed-image key includes format and flags, so one memory can have two images;
  - format 67 gets `COLOR_ATTACHMENT` usage, which is invalid for E5B9G9R9 (the fork stands in fp16).
- **Letters.**
  - Format 65 (A8) maps to `R8_UNORM` with no swizzle (`objects.rs:88` [checked]), so alpha reads 1.
  - Guess: every glyph quad then fills solid.
  - live28 line 4759 has a 2048×2048 format-65 texture (4 MiB).
  - Caveat: the offline HUD is right.

## 6. Shader translation and pipelines (all clones)

- tessera's `vendor/victory-shader` comes from the earlier private VIctory tree; only `emit/host.rs` differs. Upstream has 138
  shader commits since.
- tessera never calls `set_host_rdna`, `set_host_max_wave` or `set_raw_views` (grep [checked] for the
  first).
- **xmem's DXIL writer is not a lever.** It is the same writer in both trees, and both go
  DXIL → dxil-spirv. research/42's RADV-to-DXIL ratio is 0.63-0.97, so the inflation comes from the
  lowering.
- **Correctness, sourced:**
  - `v_div_fixup_f32` (tessera vendor `lower.rs:8983-8993`): zero over x with a NaN quotient gives Inf, not
    0 (fixed in xmem `lower.rs:10195` and nvidia `96bae95`);
  - about 15 ALU hunks in xmem (fmac with abs/neg on src2, legacy fmad, cvt NaN, add_nc clamp, writelane,
    DPP);
  - SDWA sext; sampler offsets with three fields;
  - the 16-bit raw UAV loads behind the faces (`47551da`).
- **Pipelines.**
  - nvidia `a989668`: a bounded wait for screen-pass pipelines ("no lamps" without it).
  - nvidia `ce9d136`: one frame's budget in total (321 to 193 ms, GPU 75 to 95 %, their machine).
  - tessera never waits live (`pipelines.rs:585`, a FIFO at `:690`). research/40 had 2,998 graphics and
    2,751 compute pipelines unready at presents 901-960.
- **Speed.**
  - `set_host_rdna(true)`: 18.4 to 17.6 ms on a 7900 XTX (vendor `emit/mod.rs:226-235`).
  - Mesh outputs pay for the declared maxima (`lower.rs:5177-5184`, about 860 mesh pipelines).
  - A used-pipeline set plus a pipeline cache: xmem's `library.rs` and `known.rs` (about 84,000 pipelines
    created, about 2,000 drawn).
