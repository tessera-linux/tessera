# 17. Shim boot: what the title calls up to its first Present, and what the shim does with it (2026-11-28)

Step 2 of `15-m4-plan.md`. Labels: **measured** (command or file named), **read-in-code** (file:line or file), **guess**.
`V/` is `<clones>/<private-tree>/crates/victory-gpu/src`. Nothing here ran the game or a GPU. The title has
NOT been booted on the shim; everything below about how the title reacts is unmeasured until the user's step 3 run.

## 1. Evidence used for the boot census

- **Old run log** `<work>/poc/runrec-tessera-172833.log` (read, not copied; ANSI stripped, grep). Measured lines: device
  version 0x20004 created once; DXGI chain walked to an output whose mode list reported 3840x2160; `frame interval 33.333ms` logged before the first
  Present; "frame presented frame=1" 0.66 s after device creation (14:28:34.885 to 14:28:35.543). No `method not implemented` line other than the
  pipeline-creation slots 0x1c8 (calls up to 8,192) and 0x218 (up to 32): there the old code returned E_NOTIMPL with a null out pointer and the
  title went on ("the title goes without this pipeline"). No `a queue is told to wait for a fence` line (queue Wait never called in that run).
- **Trace counts** `<work>/tessera-data/stats-trace2.txt` (earlier `tessera-trace stats`, whole trace, not only frame 1):
  CreateQueue 6, CreateAllocator 450, CreateList 625, CreateFence 5, CreateQueryHeap 5, CreateRootSignature 106, CreateCommandSignature 5,
  CreateDescriptorHeap 16, CreateResource 49,007, CreatePipeline 84,245, RegisterPagePool 1, Execute 25, Signal 23, Waits 0, Present 1.
  Doc 10 section 1.2 gives frame 1 alone: Execute 23, Signal 22, Present 1.
- **Slot census** (kept outside this repository): the "Title sites" column (static, a lower bound) and the VIctory column (a slot VIctory fills
  is one a title needed in some run: **guess**, not a call count).
- Not available: a per-slot dynamic call census of the boot. The old log only names calls that log at info level.

## 2. Boot census

"Before" = filled in the shim before this step. "Now" = after. "Matches" = return value, out-parameter and side effect compared with
what the old code did (read-in-code in `V/`) because the old code is what the title ran against.

| Call (interface, offset) | Evidence it is called at boot | Before | Now | Matches the title's need |
|---|---|---|---|---|
| `D3D12ConfigureVirtualMemoryX` | old log line "graphics virtual memory" (measured) | filled | filled | yes: range from GetSystemInfo |
| `D3D12XboxCreateDevice`, IID export | old log "D3D12.X device version=0x20004" (measured) | filled | filled, plus one log line | yes. One device per call (old: one static device); the title created one |
| Device QueryInterface to the DXGI device, DXGI GetAdapter 0x38 / GetParent 0x30, adapter GetParent, EnumOutputs 0x38, output slot 0xa8 (display mode list), factory IsCurrent etc. | old log "display mode reported" (measured) | filled | filled | yes, but adapter GetDesc reported 0 video / 0 system memory; old reported 10 GiB / 3.5 GiB. Now 10 GiB / 3.5 GiB by default, `hooks::set_title_memory` overrides |
| `CheckFeatureSupport` 0x68 | no "feature query not implemented" warning in the old log (measured absence) | filled (features 0-4) | same, plus ring note | yes, same answers as old |
| `CreateCommandQueue` 0x40, `CreateCommandQueueX` 0x180 | 6 queues (trace) | filled | filled, ring note | yes |
| `CreateCommandAllocator` 0x48, `CreateCommandList` 0x60 / X 0x248 | 450 / 625 (trace) | filled | filled | yes |
| Allocator slot 0x48 (callback) | VIctory column "yes" | unfilled (logged E_NOTIMPL path of a void stub) | filled, ignored as old | yes (old `object::ignore`) |
| Pipeline creation 0x50, 0x58, 0x1f0, 0x2b0 | 84,245 pipelines (trace) | filled | filled | as before |
| Pipeline deserialize 0x1c8, 0x218 | calls in old log (measured) | `unknown_pipeline`: E_NOTIMPL, out set to null | same | yes, identical to old |
| `CreateDescriptorHeap` 0x70, increment size 0x78, view creation 0x88-0xb0, 0x1e8, 0x230, 0x238, copies 0xb8/0xc0 | 16 heaps; 10 sites for 0x78 (static) | filled | filled | as before |
| `CreateRootSignature` 0x80, `CreateCommandSignature` 0x148, `CreateQueryHeap` 0x138 | 106 / 5 / 5 (trace) | filled | filled | as before |
| `CreateCommittedResource` 0xd8 / 0x260 / 0x3f8, heaps 0xe0, placed 0xe8, at-address 0x428, allocation info 0xc8 / 0x360, custom heap props 0xd0 | 49,007 resources (trace) | filled, memory from the process heap | filled, **committed resources take memory from the title's allocator when the host named one** (`hooks::use_allocator`), attributes as old `resource_attributes` | yes if the host passes the allocator. Old comment (`V/resource.rs:949-953`): the title places its back buffers in a block of its own and checks they fill it |
| Page-pool registration 0x250 / unregistration 0x258 | 1 call (trace) | filled | filled, ring note | yes (same handle scheme as old) |
| Queue `CopyPageMappingsBatchX` (0xf8 newer, 0xe8 older) | title streams textures by it (`V/queue.rs:1160-1170` comment); count not in the stats file | recorded only | recorded **and applied through `hooks::use_page_mapper` / `use_many_page_mapper`** with the old run lists (kinds 0-3) | yes if the host passes a mapper; with none the call still returns S_OK (old returned E_INVALIDARG then) |
| Device `CreateFence` 0x120, fence GetCompletedValue 0x40, SetEventOnCompletion 0x48, Signal 0x50, flags 0x58, GPU address 0x60 | 5 fences (trace); title reads the value at fence+0x10 (`V/fence.rs:31-39`) | filled | filled; logic split into testable parts; blocking wait logs once | yes. Value is at +0x10 (assert in code), address returned is +0x10 (test) |
| Queue `Signal` (0x80 newer, 0x70 older), second signal form 0x110 / 0x100 | 23 signals (trace) | filled; sets the fence only when `completes_immediately` | same, and this build's `NullBackend` returns true, so the value is visible when Signal returns (test) | yes |
| Queue `Wait` (0x88 / 0x78) | 0 waits (trace); no log line | filled, holds nothing | same, ring note | yes: with immediate completion nothing can wait on a value that never comes |
| Queue `ExecuteCommandLists` 0x50, extended execute 0x118 / 0x108 | 25 (trace) | filled | filled; **bottom-of-pipe writes of the lists are now stored in title memory at submission** | see 3.3 |
| Queue `GetTimestampFrequency` 0x90 / 0x80 | in the VIctory column | filled | filled | yes (100 MHz) |
| Queue markers 0x58-0x68 | VIctory fills them with a no-op (`V/queue.rs` `marker`); not known to be called | void stubs that log once | unchanged | yes: void, no title-visible effect, one log line if called |
| `SetFrameIntervalX` 0x270 | old log "frame interval" before the first Present (measured) | **unfilled** (E_NOTIMPL) | filled | yes (port of `V/frame.rs:73`) |
| `ScheduleFrameEventX` 0x278 | 3 static sites | **unfilled** | filled (S_OK) | yes |
| Frame-event wait 0x280 | 3 static sites; not logged at info in old | **unfilled** | filled: sleeps to the next tick, returns S_OK or S_FALSE on time-out, writes the token | yes (port of `V/frame.rs:160`) |
| Frame statistics 0x288 | 1 static site | **unfilled** | filled: count 0, S_OK | yes (as old, `V/frame.rs:302`) |
| Device slot 0x228 (debug error filter) | VIctory column "yes" | unfilled (E_NOTIMPL) | filled, S_OK | yes (old `ignore`) |
| `PresentX` (0x100 newer, 0xf0 older) | 1 Present in frame 1 | filled; returned the backend result | filled; also advances the Present counter and the stall guard | yes: returns S_OK with the null backend (test) |
| List `Close`, `Reset`, `ResetX`, all recording methods | 625 lists, 224 recordings in frame 1 | filled (69 of 69 VIctory rows) | unchanged | as before (research/06) |
| Device slots 0x188 (1 static site), 0x190 (1) and 0x1b8 (1) | static sites only | unfilled: log once, E_NOTIMPL / 0 | unchanged | **same as old** (old logged "method not implemented" for these and the title went on; the old log shows no such line for them, so it is unmeasured whether the title calls them at boot) |

## 3. What was filled and how

1. **Frame events** (`src/frame.rs`). The clock lives in the device (`Mutex<Pacer>`), time is passed in, so the logic is pure and tested: ticks
   are whole intervals from the start; each event kind ends once per tick; a blocking wait that is late ends at once on the tick that passed;
   `TOKEN_ON_TIMEOUT` (flag 2) hands out a token on a poll that times out; origin tokens count frames. `VICTORY_FRAME_INTERVAL_MS` is
   read as in the old code (0: never wait). `// shortcut:` event offsets are ignored and no statistics are kept (as old).
2. **Fences and completion** (`src/queue.rs`). The fence's wake-up, arm and blocking-wait logic are methods without Windows calls (the event
   setter is passed in), tested with fakes. `Signal` sets the value when the backend `completes_immediately` and the submit succeeded;
   `Wait` holds nothing. A thread that blocks on `SetEventOnCompletion(value, NULL)` logs one line first.
3. **Bottom-of-pipe writes**. The title waits in lists on memory values that an earlier list's `Write32/64BitValueBottomOfPipeX` stores
   (research/13: a 64-bit wait-value call on 0x14597xxxx with reference 1244, the Write32 at 0x1005e0000; the old log says `met=true` 12 times), and
   it asks the GPU clock with flag 1 / system clock with flag 2. The null backend now stores these at submission, in recording order,
   before `Signal`: 32-bit value, 64-bit value, flag 1 = 100 MHz ticks since device creation (never 0), flag 2 = performance counter. On
   Windows the store is `WriteProcessMemory` on this process, so an unmapped address fails and is counted instead of faulting. `TESSERA_SHIM_NO_BOP_WRITES=1`
   turns it off. The Linux build stores nothing (tests use `apply_with`). Which of these writes the title polls from the CPU is unmeasured.
4. **Hooks the old `d3d12x.rs:14-26` passes** (`src/hooks.rs`): the allocator and both page mappers are used (2 and 3 above), `on_failure` is stored
   (nothing calls it: there is no host GPU to lose), `set_logger` and `set_title_memory` are new.
5. **Null backend memory**. It kept every list and definition forever. It now keeps at most 512 MiB (`TESSERA_SHIM_RETAIN_MB`), then counts only,
   logs one line, and refuses `tessera_shim_dump_trace` (a cut trace would fail the checker). Guess: a boot run of minutes would otherwise grow without
   bound; not measured.

## 4. Diagnostics (always on)

All go through `tessera_shim::set_logger` (default: standard error). Formats:

```
tessera-shim: device created: version=0x20004 layout=newer backend=null completes_immediately=true
tessera-shim: frame interval 33333 us (title asked 33333 us, period 3)
tessera-shim: first Present after 0.662 s
tessera-shim: presents=60 elapsed=2.70s rate=29.8/s executes=140 signals=130 unfilled_calls=0 write_failures=0
ID3D12Device11::slot_51 at offset 0x198 is not written          (once per slot, unchanged format)
tessera-shim: a page mapping failed (pool 0x...), not repeated
tessera-shim: N bottom-of-pipe write(s) hit unwritable memory (counted, not repeated)
tessera-shim: a thread blocks for fence value 12 (now 9)
tessera-shim: STALL: no Present for 30 s (device created 31.2 s ago, presents so far 0, executes 4, signals 3)
tessera-shim: last fence signalled: fence 0x... value 8; last completed value read: fence 0x... value 7
tessera-shim: last 32 calls, oldest first:
tessera-shim:   +12.345s thread 3 ID3D12CommandQueue::Signal (0x80)
```

The stall guard is a thread started at the first device creation, ticking once a second. It fires when 30 s passed since the last Present
(since creation before the first), writes the report once, and re-arms when a Present arrives. The ring (32 entries, lock-free, thread index and
time stamp per entry) holds: queue and device creation, queue Execute / Signal / Wait / Present / page mappings / frequency, fence Signal and
SetEventOnCompletion, `CheckFeatureSupport`, page-pool registration, the four frame events, and every call of an unfilled slot. It does **not** hold
command-list recording calls (too many; they would push everything else out) nor `GetCompletedValue` (a poll): the last value any thread read is
printed on its own line, and so is the last value signalled. The offsets in the ring and in the report are newer-layout offsets; the name is
unambiguous for either layout.

## 5. Public surface for the facade (`victory-gpu`)

Crate root `tessera_shim::`:

| Item | Replaces in the old crate | Note |
|---|---|---|
| `device::create` (= `D3D12XboxCreateDevice`), `device::configure_virtual_memory` (= `D3D12ConfigureVirtualMemoryX`), `device::IID` (= `IID_ID3D12Device`) | `device::create`, `configure_virtual_memory`, `IID` | `unsafe extern "system" fn`: the old ones were safe. `d3d12x.rs` calls `device::create` inside an `extern "system" fn`; wrap it in `unsafe`. Taking the address for an export table works as before |
| `root::serialize`, `root::serialize_versioned`, `root::create_deserializer` | same names | `unsafe extern "system" fn` |
| `object::{HRESULT, Iid, Object}` re-exported at the crate root (`tessera_shim::{HRESULT, Iid, Object, E_NOTIMPL}`) | `victory_gpu::object::{HRESULT, Iid, Object}` | `Object` is `ObjectHeader` |
| `hooks::use_allocator(AllocRoutine, FreeRoutine)` | `resource::use_allocator` | types identical: `extern "system" fn(usize, u64) -> *mut c_void`, `extern "system" fn(*mut c_void, u64)`. Used for committed resources |
| `hooks::use_page_mapper(fn(u64, u64, u64) -> bool)`, `hooks::use_many_page_mapper(fn(&[(u64, u64, u64)]) -> bool)` | `resource::use_page_mapper`, `use_many_page_mapper` | used by queue page-mapping copies; first call wins |
| `hooks::on_failure(fn(&str) -> !)` | `victory_gpu::on_failure` | stored, never called yet |
| `hooks::set_logger(fn(&str))`, also `tessera_shim::set_logger` | (the old crate used `tracing`) | one line per call; call it before the device is created. The facade should forward to `tracing::info!` |
| `hooks::set_title_memory(video, system)` | `console::set` | the shim has no console enum; the facade maps Series X to `(10 << 30, 7 << 29)` (the default) and Series S to `(0, 7_776 << 20)` |
| `backend::{Backend, NullBackend, UnixLibrary, Batch, Recording, BackendError}`, `device::create_with_backend` | new | `Backend` gained the defaulted method `name`; implementors need no change |
| `tessera_shim_dump_trace`, `interfaces()`, `SlotInfo`, `TABLE_SLOTS` | new | unchanged |

Not provided by the shim (the facade stubs them, per plan step 1): everything else `victory_gpu::` that the HLE reaches (`host.rs`, `lib.rs`,
`files.rs`, `dstorage.rs`, `lifecycle.rs`, `xsystem.rs`, the `title_memory_*` notices; research/15 "Seams"). The shim has no place for them and
nothing in the shim reads them.

## 6. Tests and builds (measured, 2026-11-28)

The repository's own workspace did not resolve for cargo (`--locked` refused: `Cargo.lock` older than the vendored members another
agent is adding), so the shim was built and tested in a scratch workspace of two symlinks (`tessera-proto`, `tessera-shim`) with the same
package and lint settings; sources are the repository's.

| Command | Result |
|---|---|
| `cargo test -p tessera-shim --offline` (scratch workspace) | 5 runs of 38 passed, then 39 passed after the retention test was added (8 before this step) |
| `cargo clippy -p tessera-shim --all-targets --no-deps --offline -- -D warnings` (same) | clean |
| `python3 tools/generate-shim-slots.py --check` | exit 0 (slot census unchanged, no generator edit needed) |
| `sh tools/build-windows.sh` (as it is) | finished, no warnings; `tessera_shim.dll` rebuilt |
| `sh crates/tessera-shim/tests/wine/build.sh` then the self-test under Wine (`WINEPREFIX=<work>/prefix`, `pgrep -af 'victory\.ex[e]'` empty first) | exit 0, `shim-selftest: OK`; shows the new lines (device created, first Present) |
| `sh tools/policy-check.sh` | `policy: clean` |

New tests: frame clock (ticks, tokens, time-out and TOKEN_ON_TIMEOUT, late waits, zero interval, interval change, 60 ms flips), frame events
through the device table, fence arm / advance / blocking wait / failing event, Signal visible through GetCompletedValue and fence+0x10
for both layouts, non-completing backend leaves the fence, Present counter line, device-creation line, unfilled slot logged once, logger hook,
allocator attributes and free, bottom-of-pipe write decoding and application, page-run to mapping conversion, call ring, stall decision and guard,
retention limit.

## 7. What could still stall or break the boot, ranked

All of this is **guess** until the user's run; the first two are what the old code needed and the shim now depends on the host for.

1. **The host does not pass the allocator, or the page mappers.** Without `use_allocator` committed resources live in the process heap and the title's
   back-buffer placement check (old comment) may fail; without a mapper `CopyPageMappingsBatchX` maps nothing and the title touches unmapped
   pool/alias pages. The facade must forward the three hooks from `d3d12x.rs`. The log has no line for "mapper not set": check the facade.
2. **Memory the GPU would write and the CPU reads.** Only bottom-of-pipe values and timestamps are produced. Query results (`ResolveQueryData`, 1 in frame 1),
   shader/copy output the title reads back, and the 32/64-bit wait-value methods on values from shaders are not. A title spinning on one shows in the stall report as
   a stuck thread with a recent `GetCompletedValue` value or no recent call at all.
3. **CPU-side waits on a memory value outside fences** (nothing in the shim answers them). Unmeasured whether the title does it; the 88 writes per frame go
   to 4 slots (research/13).
4. **Frame-event semantics.** The port matches code that ran the title for minutes (old log, 85 frames), but the shim's device now owns the clock, so a
   title creating a second device would get its own clock (old: one global). If the origin wait with flag 2 or the flip wait is called with kinds above 2 they
   share kind 2's tick history (as old).
5. **Unfilled slots the title may call at boot**: Device slots 0x188, 0x190 and 0x1b8. Same
   result as the old code, which ran; the first one returns 0 where the old returned E_NOTIMPL in rax (low 32 bits equal 0x80004001): unmeasured whether the
   title reads it.
6. **Pipeline deserialize 0x1c8 / 0x218 returning E_NOTIMPL** thousands of times: as old, but each call logs nothing in the shim (the old logged 4 + powers of two).
   The unfilled-slot line does not fire for them because they are filled with a failing function. A title that needs those pipelines would not stall here
   but would draw nothing; irrelevant to a null-backend boot.
7. **Thread and time**: the guard thread and `std::thread::sleep` in waits run in the title's process; the old code did the same, so no new class of risk, but
   the guard thread is new and unmeasured under Wine on the full title (it ran in the self-test).
8. **Memory growth** of the null backend is capped at 512 MiB of records; past the cap the trace is lost but the boot goes on.
9. **Adapter description**: reported memory now 10 GiB / 3.5 GiB, LUID 1, vendor AMD, device id 0 (old: same except the name string).
