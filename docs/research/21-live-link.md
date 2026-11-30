# 21. The live link: the native renderer takes the shim's batches (2026-11-28)

Labels: **measured** (a command that was run, named), **read** (file or function), **guess**. Written by an agent
that must not use the GPU: **nothing in this note was run on a device**. Pure-CPU tests were built and run only where
the text says so (see "What is verified"); the rest compiles and is for the coordinator's card runs.

## What was built

| Piece | Where | What it does |
|---|---|---|
| ABI 3 | `tessera-proto/src/native.rs` | four new entries and blocks (table below); `ABI_VERSION` 3 |
| Copy stage | `tessera-render/src/world.rs` (`World::new_live`, `stage`, `TitleSource`, `SelfMemory`) | title memory is copied from title addresses into pool pages, keyed by title address |
| Engine core | `tessera-render/src/submit.rs` | `Engine::execute_words` (the one core; `Engine::execute` loads recordings from a `TraceFile` and calls it), `Engine::live`, `RetireList`, `after_submit`, `presented_rgba` |
| Live driver | `tessera-render/src/live.rs` | `Live`: a thread that owns the engine, a bounded queue of `OwnedBatch`, progress, presented picture |
| Translation switches | `tessera-render/src/lists.rs`, `pipelines.rs` | non-blocking pipelines, preflight |
| Unix library | `tessera-native/src/lib.rs` | `live_init`, `live_submit`, `live_wait`, `live_presented` |

Replay keeps its behaviour by construction: `Engine::execute` does what it did (load the words, then the same body),
`World::new` is unchanged, `Engine::live` is `None`, `ListEnv::live` is `None`, the fence wait is `u64::MAX` as before.
**Not yet checked on the card**: 9,381 of 9,386 issued (the coordinator checks).

## Design as built

- **One owner thread.** `Engine` holds `Rc`/`RefCell` (read: `submit.rs`, `objects.rs`) so it cannot cross threads.
  `Live::start` spawns `tessera-live`, which makes the device, the world and the engine and then loops over a bounded
  channel (`queue_depth`, default 8). Every other thread only copies a batch and sends it.
- **Batch = what `Backend::submit` receives** (read: `tessera-shim/src/backend.rs` `Batch`): `definitions` (words),
  `recordings` (`tag`, words) and `queue` (words). The thread applies the definitions with `Engine::apply_object`
  (same call replay makes), then walks the queue records in order: `Execute` -> `execute_words` with the recordings
  named by tag from the batch; `Present` ends a frame; `Signal`, `Wait`, `CopyPageMappings` are counted and ignored
  (as in replay, `submit.rs` header shortcut).
- **Release deferred.** In live mode `ReleaseObject` goes into a `RetireList` with the number of the last submission
  handed out; the host object is destroyed when `done_sub >= that number` (`Engine::retire_ready`). Today the engine waits
  for every fence before the next batch, so the wait is always already over and a release is applied at once; the
  list is the mechanism that stays correct when submissions overlap. Unit test `a_release_waits_for_the_submissions_that_were_out_when_it_arrived`.
- **Definitions at run time.** Resources, views, shapes, heaps, signatures and pipelines arrive in `definitions` and go to
  `apply_object`. The shim records shader bytes inline in the stage subobjects of `CreatePipeline` (read:
  `tessera-shim/src/pipelines.rs` `Bytecode::store`); `Core::define` hashes them (BLAKE3), keeps the bytes once in
  `Pipelines::add_shader` and rewrites the record to the form the builder knows (`ShaderRef` by hash).
- **Pipelines never block.** `Pipelines::poll_variant` queues the build of the (pipeline, attachment formats) variant and
  answers `NotReady`; the draw is dropped with the reason "the pipeline is not built yet" and counted in
  `Stats::pipeline_unready`. Not cached, so the next recording asks again. `LIVE_BLOCK_PIPELINES` (flag, or
  `TESSERA_LIVE_BLOCK_PIPELINES=1`) restores the waiting for a picture with no holes.
- **Texture budget, reach rule, indirect clamp**: unchanged code paths (clamp is on unless `TESSERA_INDIRECT` says otherwise,
  read: `indirect::Mode`).
- **Preflight per submission** (draw-level, a count each): the classes `dry::classify_finding` marks `CanHang` that a
  translation can see: a root view a shader reads holds 0 or an address outside the title range; a viewport that is
  NaN/infinite, empty, larger than 16,384 or has depth outside 0..1 (the viewport is not set; the previous or the
  render-area default stays); a colour or depth attachment whose sample count differs from the pipeline's; an attachment
  whose resource flags do not allow it. Counted in `Stats::preflight_refused`. **Not covered**: the dry walk's other
  unclassified kinds ("not classified: treated as able to hang"), because they need the whole-trace model.
  The dry run itself (`dry.rs`) cannot be run on one live submission: it reads a trace file and keeps its own memory model.
- **Lost device.** `vkQueueSubmit` and the fence wait map `ERROR_DEVICE_LOST` and `TIMEOUT` to `RenderError::DeviceLost`.
  The fence wait has a timeout in live mode (`TESSERA_LIVE_FENCE_TIMEOUT_MS`, default 10,000). On loss the thread logs
  `tessera-live: DEVICE LOST: ...`, sets the state, wakes every waiter and (default `TESSERA_LIVE_ON_LOST=exit`) calls
  `_exit(87)` after flushing stderr; `stop` keeps the process for tests. A panic marks the state FAILED and the thread
  keeps completing serials without work, so the title cannot hang on it. **Not tested on a device.**
- **Locking.** Pool entries still use the global mutex (they are short). Live entries hold a `RwLock` only to clone an
  `Arc<Live>`. `submit` holds the serial lock only while it sends to the channel; `wait`, `progress`, `latest_presented`
  use other locks. A `submit` blocks only (a) while the queue is full and (b) in the default synchronous-stage mode until
  that batch has been translated and its commands handed to the queue (below).

### Synchronous stage (default) and why

The copy stage reads title memory when the renderer *walks* a range, i.e. during translation. If `live_submit` returned
at once, the title could overwrite an upload buffer before the walk reads it. So by default `live_submit` returns after
`vkQueueSubmit` of that batch (`Engine::after_submit`) and before the GPU finishes. `LIVE_ASYNC_STAGE` (flag) returns
at once. **Guess**: the default costs the title thread the translation time of the batch; the dry/replay CPU figure for
a 48,034-call frame is 9.3 ms over all threads (STATE.md, synthetic grid), the real title's frame is not measured.

## The unix-call ABI (version 3)

Entries 0 to 9 are unchanged in layout (version 2). `init` refuses a caller that was built for another version.

| # | Entry | Block (bytes) | In | Out | Status values |
|---|---|---|---|---|---|
| 10 | `LIVE_INIT` | `LiveInitArgs` (120) | title range (`title_base`, `title_span`), `pool_bytes` (0: 4.5 GiB), `data_dir` (C string or 0), `view_heap_slots` (0: 1,245,184), `pipeline_threads` (0: 4), `flags` (`LIVE_ASYNC_STAGE`=1, `LIVE_BLOCK_PIPELINES`=2), `present_every` (0: env or 30), `queue_depth` (0: 8) | `device_name` | OK, BAD_ARGUMENT, NO_VULKAN, POOL_STATE (already running) |
| 11 | `LIVE_SUBMIT` | `LiveSubmitArgs` (64) with an array of `LiveRecording` (24 each) | `definitions` + words, `recordings` + count, `queue` + words | `serial`, `state` | OK, BAD_ARGUMENT, BAD_RECORDS (damaged words; nothing queued), DEVICE_LOST (state in `state`), NOT_LIVE |
| 12 | `LIVE_WAIT` | `LiveWaitArgs` (96) | `after`, `timeout_ms`, `flags` (`LIVE_WAIT_POLL`=1) | `completed`, `submitted`, `executes`, `presents`, `issued`, `dropped`, `unready`, `refused`, `pages_copied`, `state` | OK; DEVICE_LOST when the state is not running |
| 13 | `LIVE_PRESENTED` | `LivePresentedArgs` (40) | `buffer`, `capacity` | `bytes`, `present_number`, `width`, `height` | OK (bytes 0: none kept yet), BAD_ARGUMENT (buffer too small), NOT_LIVE |
| 5 | `SHUTDOWN` | `ShutdownArgs` | | | also stops the live renderer (waits at most 10 s) |

- **Present has no entry of its own**: the shim already sends a `Present` record in the `queue` words of a batch
  (read: `queue.rs` `present` goes through `event`), which is what carries the planes. `LIVE_PRESENTED` is the way back.
- **Memory notices: none.** The walk reads title memory by address (copy stage), so the xmem layer tells the renderer
  nothing. Consequence: memory the title unmaps stays in a pool page until the walk names the slot again and finds it
  unreadable (then the slot is unmapped); a freed title range is not returned to the pool (gap below).
- **Completions**: `completed` is the highest serial n such that every batch up to n has finished on the GPU (batches are
  processed in order and each is waited for), or was refused. The shim signals the fences of batches up to `completed`.
- **Per-batch crossing, measured sizes.** From the run-3 trace (`tessera-trace dump <trace>`, summed by awk): 672
  recordings hold 4,854,592 bytes for 153,492 list records = **31.6 bytes a record**. So a frame of about 50,000 list records
  is **about 1.6 MB** of recording words, copied once by `live_submit` (a `memcpy`; **guess** 0.2 ms), plus one 120-byte-class
  `Execute`/`Signal`/`Present` record per queue operation and the definitions made since the last batch. Definitions in the
  recorded timeline are 83.2 MB over 195 chunks (measured, the whole first three frames including 84,246 pipelines and
  134,615 objects); in steady state they are small (**guess**: kilobytes per frame), but the first batches carry
  the creation of everything. With the shim's inline shader bytes every pipeline brings its shaders again: the trace has 19,104
  distinct containers (197.8 MB, measured) for 84,246 pipelines, so the bytes crossing are a multiple of that (**not measured;
  guess** a few times 200 MB). That is the first thing to fix on the shim side if the first batches are slow
  ("Gaps", item 3).

## The copy stage

Scheme (all read in `world.rs`):

1. `World::new_live(gpu, plan, title_base, span, source)` reserves the title range at any free place (the offset form that
   replay already supports) and makes the pool and sparse mirror over it. **Nothing is mapped at title addresses.**
2. Every `World` call that names a title range (`gpu_view`, `ensure_range`, `materialize`, `read`, `read_lenient`,
   `for_each_part`, `fully_shown`) first calls `stage(a, len)`. That is the walk: the translator already names exactly the
   vertex and index views, root views (the rest of the containing buffer), indirect argument and count buffers, copy sources,
   descriptor heaps (`for_each_part`), and texture memory of reached textures (`read`/`read_lenient`).
3. `stage` handles each 64 KiB slot once per submission (`begin_submission` bumps an epoch): read the slot's bytes from the
   title (`TitleSource`; `SelfMemory` uses `process_vm_readv` on our own pid, which returns a short count for unmapped memory, with
   `/proc/self/mem` as a fallback if the call is refused), in runs of up to 64 slots per call, then 4 KiB pieces after the first
   fault; hash the 64 KiB (four-lane multiply/rotate, 64 bits, `page_hash`); compare with the hash of the last copy.
   - equal and shown: nothing;
   - all zero and the slot has no pool page: shown without one (reads zero on the GPU, as a data-less page in replay);
   - else: give the slot a pool page (page id = slot number + 1) if needed and write the bytes.
   - not readable at all: the slot is unmapped (unbound), its hash cleared; partly readable: the unreadable 4 KiB pieces are zero.
   Pages no call names are not touched ("unbound" as far as the GPU is concerned: nothing is bound for them).
4. Per-page state is two numbers (epoch, hash) in a hash map keyed by slot, only for slots ever named.

The hash is not a generation counter: Wine gives no write notification here. A change is missed with a probability of about 2^-64
per changed page (**guess**; not a cryptographic hash).

`// shortcut:` (also in the code): the stage costs a read and a hash of every named page on every submission; the GPU never writes
back into title memory, so the CPU never sees GPU output, and a page that the GPU wrote and the title did not change keeps the GPU
bytes only until the title changes any byte of it (then the whole 64 KiB is replaced). Where the title blocks on GPU output the
shim already writes the bottom-of-pipe values itself.

### Cost per frame (from the dry walk of frame 1, run-3 trace)

Source: `tessera-data/dry12-c-frame1.txt` (a dry run written earlier; **I did not rerun it**).

| What | Measured figure | Pages (64 KiB) | Bytes |
|---|---|---|---|
| view heap, every submission that sets it | heap record `start 0xa650000 end 0xcc50000`, 1,245,184 slots of 32 bytes | 608 | 39,845,888 |
| textures reached, declared-extent rule | "declared extent: 451 textures (0.71 GiB console bytes)"; "+64: 476 (0.74 GiB)" | about 11,600 to 12,100 | 0.71 to 0.74 GiB |
| vertex buffer views | 58 views, "mapped" | not summed by the dry walk | unmeasured |
| index buffer views, root views (15,069 + 3,155 + 614 set calls), indirect arguments (6,332 commands), copy sources (33) | counts only | unmeasured | unmeasured |

So **the first frame stages at least 0.75 GiB (about 12,000 pages)** from the textures and the heap. Per later submission the heap is read
and hashed again (the heap is named by `mirror.sync` for every submission that sets it): frame 1 has 23 executes, so **about 0.9 GB of
heap reads a frame** (23 x 39.8 MB, arithmetic from the two measured numbers). Textures are staged when they first become reached; their
re-read depends on the reach rule (`reach.rs` settles new slots only), so after the first frame they are not named again by the
descriptor mirror. A frame that changes no texture then costs the heap reads (about 0.9 GB) plus the vertex/constant/index pages
(unmeasured). **Time is not measured**: process_vm_readv plus a hash at an assumed 5 to 10 GB/s would be 0.1 to 0.2 s a frame for
the heap alone (**guess**). The live log prints the real count and milliseconds every present (below). The cheap fix when it matters:
stage the heap once per frame (not per submission), or watch its pages by hash only every k submissions.

## Present for this stage

- The title presents **resource ObjectId(83886082)** (kind Resource, index 2). Measured (`tessera-trace dump <run-3 trace> --frame 1`,
  `Present { planes: [Plane { token: 1241, resource: ObjectId(83886082), resource_count: 1 }] }`; its `CreateResource` in frame 0):
  **dimension 3 (2D texture), 3840 x 2160, 1 mip, DXGI format 28 (R8G8B8A8_UNORM), 1 sample, flags 3145733, size 33,423,360 bytes**,
  at title address 562,495,488. It is an ordinary texture the title renders into, so the renderer reads the Vulkan image back.
- Every `present_every`-th present (and the first; default 30; `TESSERA_LIVE_PRESENT_EVERY` or `LiveInitArgs::present_every`):
  `Engine::presented_rgba` reads back mip 0 (the same readback and RGBA8 conversion as `Engine::dump_targets`, the frame-1 dump
  code) and `png::write_image` writes `$TESSERA_DATA_DIR/live/present-NNNNNN.png` (stored deflate: a 3840 x 2160 file is about 33 MB;
  the PNG writer has no compression).
- The window agent: `Live::latest_presented() -> Option<Arc<Presented>>` (RGBA8, `number`, `Image`), `Live::set_present_every(1)` for
  every frame, or the unix entry `LIVE_PRESENTED` from the Windows side. Only presents that are kept can be read.
- **Known limit**: an image that was never drawn to in a submission reads back as undefined content (`presented_rgba` flushes a
  pending layout change first). The scenes (`triangle`) are drawn into the presented target.

## "For the shim" (the exact change; `crates/tessera-shim` is not mine)

Types are in `tessera_proto::native` (the shim already depends on `tessera-proto`).

1. **Backend**. Replace the body of `UnixLibrary` in `backend.rs`:

```rust
pub struct UnixLibrary {
    handle: u64,                       // from NtQueryVirtualMemory(MemoryWineLoadUnixLibByName) on "tessera_native.so"
    pump: Mutex<Pump>,                 // see 3.
}
impl UnixLibrary {
    pub fn connect(title_base: u64, title_span: u64) -> Result<UnixLibrary, BackendError>; // INIT (ABI 3), then LIVE_INIT
    fn call<A>(&self, entry: u32, args: &mut A) -> u32; // __wine_unix_call_dispatcher(handle, entry, args as *mut _)
}
impl Backend for UnixLibrary {
    fn name(&self) -> &'static str { "unix-library" }
    fn submit(&self, b: Batch<'_>) -> Result<(), BackendError>; // = submit_serial(b).map(|_| ())
}
// New, so that Context can complete fences (a default method returning Ok(0) on the other backends):
fn submit_serial(&self, b: Batch<'_>) -> Result<u64, BackendError>;
```

   `submit_serial`: build `Vec<LiveRecording { tag, reserved: 0, words: r.words.as_ptr() as u64, count: r.words.len() as u64 }>`
   from `b.recordings`; fill `LiveSubmitArgs { definitions: b.definitions.as_ptr() as u64, definitions_words, recordings, recording_count,
   queue: b.queue.as_ptr() as u64, queue_words, ..Default::default() }`; call `entry::LIVE_SUBMIT`; map the status:
   `OK -> Ok(args.serial)`, `BAD_RECORDS -> Err(InvalidRecords)`, `DEVICE_LOST | NOT_LIVE -> Err(DeviceLost)` (new `BackendError`
   variant; log once; the title keeps running without a picture), anything else `Err(NotConnected)`. All pointers are title-process
   addresses; the entry copies everything before it returns (so `Records`' storage may be reused at once).
   (Read: the pool entries already take title addresses as `u64`, e.g. `PoolMapArgs::address`; that one process holds both sides is
   the task's premise and `PoolSelfTest` ran under Wine in the pool tests.)

2. **Context**. `Context::submit` currently holds `state` (the definitions) across `backend.submit`. In sync-stage mode that lock
   is held for the translation of the batch, so other threads creating objects wait. Either call with `LIVE_ASYNC_STAGE` (title
   memory race, see above) or take `std::mem::take` of `state.pending` and release the lock before the call (the definitions
   of a later batch must still arrive after this one: keep the serial order by taking the definitions under a short lock
   and calling the backend under a second `Mutex<()>` that only orders submits).

3. **Fence completion** (`completes_immediately() == false` for this backend). After `submit_serial` returns `serial`:
   - for a batch whose queue records hold a `Signal`, remember `(serial, fence object, value)`;
   - for an `Execute`, remember `(serial, Vec<BottomWrite>)`: collect `bottom_writes(recording.words, ..)` at submit time (the
     words are borrowed only for the call) and apply them with `store` when the serial completes (what `apply_bottom_writes` does now
     for the null backend);
   - a pump thread loops `LIVE_WAIT { after: last, timeout_ms: 100, flags: 0 }`, and for every `completed` above `last` signals the
     remembered fences and applies the remembered writes of serials up to `completed`; on `status::DEVICE_LOST` it stops signalling
     and logs once. `Wait` records need no work (the engine ignores them: known gap).

4. **Init** (where the device-creation log line is written): `entry::INIT` with `ABI_VERSION`, then `LIVE_INIT` with
   `title_base`, `title_span` and `flags: 0`. The range: the recorded title range was `0x10000 .. 0x10e2530000` (dry output, measured
   from the run-3 trace's memory records; a live title may use another range: memory outside it is refused with a named
   error and the draw is dropped). Suggested: `TESSERA_TITLE_RANGE=base:span` override, default that range.
   `view_heap_slots` 0 means 1,245,184 (the trace's largest heap); a larger heap is a named error.

5. **Presented picture** (window agent, later): `entry::LIVE_PRESENTED` with `buffer: 0` to learn `bytes`, then with a buffer.

6. **Shader bytes once.** The pipeline definition records now carry the shader bytes inline in every pipeline. Not required for
   a first picture; when the first batches are slow, hash each container on the Windows side (BLAKE3), send the bytes in the batch
   of its first use, and put a `ShaderRef { stage, hash }` in `CreatePipeline::shaders` afterwards. The native side already
   takes both forms (`Core::define`), but it has no entry to receive a container separately: that would be a fifth live entry
   (`LIVE_SHADER`), not built.

7. **Pipeline state** (shim gap, read: `pipelines.rs` "shortcut: VIctory reads only this description's head"): a graphics pipeline
   made by `CreateGraphicsPipelineState` records shaders and root signature only; blend, rasteriser, depth-stencil, render target
   formats and topology are missing, so the renderer uses defaults (blend off, depth test on, cull back). Pipelines made from a stream
   (`CreatePipelineState`) keep those subobjects. This will show as wrong pictures, not as a hang.

## The indirect clamp fix (requested separately)

Problem (**measured by the coordinator**: `t1.txt`, `t2.txt`, `t3.txt`, `bd-a.txt`): four submissions print "emptied for the budget"
with about 160, 371, 239 and 83 records while 0.24 to 11.7 M work units were charged against 2^29. **Read in code** (previous agent,
`docs/research/18`, suspect S1): `shaders/indirect_clamp.comp` charged the budget with a compare-and-swap loop that gave up after
64 tries and then emptied the record; that the cause is contention is a **guess**.

Fix (written; **not run on a device**): the loop is gone. A record that costs `cost` does
`prev = atomicAdd(budget.w[0], cost)`; it fits when `prev <= limit && limit - prev >= cost`; if it does not fit it takes its charge
back with `atomicAdd(budget.w[0], 0u - cost)`, becomes an empty record and counts in word 1. A record is therefore emptied only if the
records charged before it left no room, so with a total demand within the limit nothing is emptied (the proof: a charge is taken back
only by a record that found no room; if no record finds none, nothing is taken back and the sum never exceeds the limit). The
counter can wrap only if the costs of records in flight at once exceed 2^32 minus the limit (a record costs at most 2^26; the default
limit is 2^29, so more than 56 failing records in flight at the same instant while the budget is already spent: a case where the budget
is spent anyway, and a wrap would let later records run: **not bounded here**, noted). `src/indirect_spirv.rs` was regenerated with the
command in its header (`glslangValidator -V --target-env vulkan1.3`, then `spirv-val --target-env vulkan1.3`: valid, 2,052 words);
the unit test `the_shader_source_has_the_same_limits` still compares the shader's constants with `indirect.rs`.
**Check on the card**: frame 1 must print `0 emptied for the budget` on every submission of the replay.

## What is verified

- Built clean (release, `--locked --offline`, with `dxil-spirv`) and clippy clean (`-D warnings`, all five crates, `--all-targets`, also
  `tessera-render` with `--features dxil-spirv`); `sh tools/policy-check.sh` prints `policy: clean`. The tests below were run and passed.
- Pure-CPU tests (names exact): in `tessera-proto`: `native::tests::blocks`; in `tessera-render` lib: `world::tests::read_slots_reports_whole_partial_and_unreadable_slots`,
  `world::tests::the_hash_sees_every_change_and_every_zero_page`, `world::tests::the_stage_decision_copies_only_what_changed`,
  `world::tests::self_memory_reads_our_own_bytes_and_stops_at_unmapped_memory`, `submit::tests::a_release_waits_for_the_submissions_that_were_out_when_it_arrived`,
  `live::tests::a_batch_validates_and_counts_its_records`, `live::tests::progress_waits_wake_on_completion_and_time_out`,
  `live::tests::config_defaults_are_the_documented_ones_and_a_bad_range_is_refused_before_any_device`,
  `indirect::tests::the_shader_source_has_the_same_limits`; integration: `live::batches_carry_the_same_records_as_the_file_path`;
  in `tessera-native`: `tests::live_entries_refuse_before_init_and_bad_ranges`.
- Needs a GPU, not run by me: `live::live_path_draws_the_triangle_scene` (`#[ignore]`, feature `dxil-spirv`), the existing scene tests,
  `tessera-native` `entries_work_without_wine`, the replay of the run-3 trace.

## What the coordinator runs on the card, in order

1. **Regression of replay** (one card run, as before): `TESSERA_TEXTURE_BUDGET_GIB=3 tessera-replay <run-3 trace> --frame1`. Expect 9,381 of
   9,386 issued as before and, with the clamp fix, `0 emptied for the budget` in every "indirect GPU clamp" line.
2. `cargo test -p tessera-render --features dxil-spirv --test scenes` (the four scenes through replay, unchanged paths) - then
   `cargo test -p tessera-render --features dxil-spirv --test live -- --ignored live_path_draws_the_triangle_scene`: the scene through
   `Live::submit`, the copy stage and `presented_rgba`. Expect: zero dropped, zero refused, zero unready (it blocks pipelines),
   pictures equal to the scene's promise. If it fails with `dropped > 0`, `drop_reasons` is in the live log.
3. Under Wine, rebuild the C tests with ABI 3 (`pool_test.c` and `fault_test.c` now pass 3) and run the existing pool tests as before.
   Then, once the shim change is in, the title with `TESSERA_LIVE_ON_LOST=exit`, `TESSERA_LIVE_PRESENT_EVERY=30`, short run.
4. If the first run shows `unreadable` equal to `slots` in the copy-stage line, `process_vm_readv` and `/proc/self/mem` are both
   refused under Proton: that is the one thing the copy stage cannot work around.

## What the first live run should show in the log (stderr of the Wine process)

```
tessera-live: device AMD Radeon RX 6800 (RADV NAVI21); title range 0x10000..0x10e2540000; pool 4608 MiB; picture every 30 presents in <dir>/live
tessera-live: present 1: executes N, draws issued I dropped D (unready pipelines U, preflight refused R), recordings ..., pipelines built (S, P), copy stage S slots (...) T ms, releases applied ..
tessera-live: first drop reasons: [...]
tessera-live: wrote <dir>/live/present-000001.png (3840x2160)
```
- First presents: `unready` large and falling (pipelines build on four workers: 84,246 defined, about 1,506 distinct states; **guess** a
  few seconds to warm up), `dropped` equal to `unready` plus the replay's known drops (about 5 of 9,386 in replay).
- `issued` near the title's draws per frame (29,615 draws were caught in a minute by the null backend; **measured by the coordinator**).
- `copy stage`: `slots` in the thousands at present 1, `copied` high at the first present and low after; `unchanged` dominates; `ms` is the real
  cost of the stage and decides whether the first picture is smooth (it will not be at 30 fps with the heap re-read per submission).
- `preflight refused` should be 0 or small; each is a draw that would have been a device risk.
- A picture file at present 1 shows whatever the first presented frame holds (likely a boot screen or black: **guess**).
- A lost device prints `DEVICE LOST: ...` and the process ends with status 87.

## Gaps before a first live picture, ranked by how certain they are to bite

1. **Pipeline state missing for `CreateGraphicsPipelineState`** (certain: read in the shim). Wrong blend/depth/cull on those pipelines.
2. **First frames have holes** (certain by design): a variant is built the first time a draw needs it; until then the draw is skipped. Use
   `TESSERA_LIVE_BLOCK_PIPELINES=1` for a first picture.
3. **Inline shader bytes in every pipeline definition** (certain in structure; size unmeasured): CPU and memory spike at start; hashing 84,246 pipelines' shaders.
4. **The copy stage re-reads the 39.8 MB heap every submission** (certain by arithmetic above; time unmeasured). Speed, not correctness.
5. **Texture conversion is not redone when texture memory changes** (read: the uploader converts an image once, `ImageObj::uploaded`).
   Streamed textures stay as first seen. The copy stage does notice the change (it restages the page); nothing converts it again.
6. **Image memory is never freed** (read: `Objects::release_resource` "its image memory stays in its block"): a title that creates and
   releases textures grows device memory without bound; the pool of title copies is also never shrunk (no eviction; a full pool is counted as `pool full`).
7. **GPU output never reaches title memory** (shortcut by decision): anything the title reads back from GPU buffers sees old bytes.
8. **Waits, queries, `CopyPageMappings`, timestamps are ignored** (read: `lists.rs` `support`); the shim completes fences, the engine
   never blocks the GPU on a memory value (a `Wait64BitValueX` on a value the CPU will write later is not honoured).
9. **Title range is an input** (a guess of `0x10000..0x10e2530000` from the trace). Reading outside it counts as unbound.
10. **`process_vm_readv` under Proton is not measured** (fallback to `/proc/self/mem` exists, also unmeasured).
11. **Lost-device exit path is untested** on a device (code reviewed only); `_exit(87)` from the unix library inside Wine is not measured.
12. **Preflight covers four classes**, not every kind the dry walk can mark `CanHang`; an unknown hang class would reach the device.
13. **Sync-stage holds the shim's definitions lock** (read: `Context::submit`) for the translation time of a batch.
14. **The window**: nothing displays yet; pictures are PNG files and `latest_presented`.
