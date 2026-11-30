# The trace recorder (a patch to a copy of VIctory)

Status: written and built 2026-11-28. **Run once in the game (2026-11-28 16:33 local): the snapshot completed
and then the game went silent for five minutes; the cause is not proven** (see "The first run" below). The
build of the evening of the same day adds a watchdog, heartbeat lines, a side file for definitions and the
allocator fix; **it has not been run in the game**. Where a number comes from a document or from reading
code, it says so. Labels as in
`docs/trace-format.md`: **(measured: ...)** a command that was run, **(read: file:line)** the code says
so, **(doc: ...)**, **[guess]**, **[unknown]**.

## State of the stall investigation (2026-11-28, night; read this first)

**Where it stalls (measured, log `poc/runrec-tessera-170827.log`, lines 18628-18780):** executes 1 to 23 run,
then `present 1 begins/ended in 0 ms` (line 18674-18675, after 23 executes), then executes 24 and 25 end, and the
last line of the log is `execute 26 begins` (line 18780). So the stall is the third submission after the first
present, not the first one. After that line the code runs `lock(core).next_seq()` (capture.rs, step still IDLE, no
tick), then `progress.at(EXEC_RECORDINGS)`.

**Verdicts, from reading code and one Wine test (no game run was made in this investigation):**
- (a) logging: **open**. `victory-core/src/logging.rs:20-35` is `tracing_subscriber::fmt` to `io::stderr`: no
  channel, no non-blocking writer, no lock of VIctory's own; only std's stderr lock. The old watchdog's first
  action is `format!` + `tracing::error!`, then `victory_loader::dump_stacks` (allocates a `Vec`, `String`s): all
  of it can be blocked by the logger or the heap. Not shown blocked.
- (b) heap: **open**. The global allocator is `Counting` over the system allocator (`victory-gpu/src/copystat.rs:568`,
  the process heap). The test below proves that one thread holding the heap lock blocks every allocating thread
  under Wine (`alloc-blocked` stayed blocked 500 ms). What is *refuted by reading*: the recorder guarding heap pages.
  Its scope comes from its own page table of the title's xmem mappings and `shadow::spans`, and
  `watch::track` says "Other process memory is not tracked" (`watch.rs:345-347`). Not measured at run time.
- (c) loader lock / thread creation: **open**, nothing read points at it (the recorder makes `tessera-rec`,
  `tessera-defs`, the watchdog once, at start).
- (d) watchdog logic: **refuted as a logic error**: the unit test `tests.rs:542` (a step that never returns gives the
  WATCHDOG line) passes natively (14 passed, 1 ignored, run tonight). The code path says it must have spoken after
  20 s in a ticking step, or after 60 s while idle; it did not in 157 s. **Inference, not measured:** its first
  action (format, log) was itself blocked, which points at a process-wide block (a, b or c) and not at a recorder lock.
- (e) execute 26: **open**. Nothing in the log or the partial trace singles it out (execute 25 wrote 32,048 KiB).
  What differs from VIctory without the recorder is the extra tracking below.
- **What the recorder tracks that VIctory did not:** `Host::track` called `watch::track(start, len, views = true)`
  for every run of the scope (8,228 MiB, 131,648 pages in run 2); with `views = true` VIctory guards view memory
  read-only by its own hand (`watch.rs:1284, 1312-1325`), which it did not do for these ranges before (askings 2,192
  MB then 41,177 MB in run 1). That is title memory (xmem views), not heap or stacks (by construction, read). A
  write by any code to such a page, including Wine's own file reads into title buffers, faults. [guess] That could
  block a thread inside a Wine or heap lock; not shown.

**What was changed (built, `target-recorder`, not run in the game):**
1. `victory-tessera/src/rawdump.rs` (Windows): a reporter that does not allocate, log or lock. Opened at start
   (`watchdog-<pid>.txt` in the trace folder, raw `WriteFile`), it formats on the stack, enumerates threads with
   `NtGetNextThread`, suspends each only while its registers and the top 16 KiB of its stack are copied, and writes
   per thread: id, name, rip, rsp and every stack word that points into victory.exe, ntdll, kernelbase, kernel32,
   win32u, d3d12, dxgi, vulkan: `module+offset`, plus a `module base size` line for each. Symbolise offline:
   `llvm-symbolizer --obj=victory.exe --relative-address 0x<off>` (the offsets are relative to the image base).
2. A second watchdog thread `tessera-rawdog` (`victory-gpu/src/tessera_trace.rs`, `start_raw_watchdog`): while a capture
   is active it writes one `beat:` line a second, and when none of ticks, executes, presents, call number or
   step moved for `VICTORY_TESSERA_STALL_S` it writes `STALL:` (step, detail, range, counts), `locks`, cancels
   with atomics only (recorder off) and then writes the threads. The log watchdog no longer calls `dump_stacks`.
3. Lock notes in atomics (`Progress::locks`): thread id waiting for `core`, last to take `core`, same for the
   trace file lock. The last taker is the holder only while nobody took the lock since. VIctory's `watch::GUARDS` and
   the log writer have **no owner note** (not added: would change VIctory code in the hot path).
4. `VICTORY_TESSERA_TRACK=title|all`. **Default `title`**: view memory is not guarded (`views = false`,
   `watch.rs:1323` returns `None`), such runs fall to the hash comparison (capped by `COMPARE_MB`, 64 MB), the rest is
   reported as not followed; the trace may therefore miss page changes in view memory. `all` is the old behaviour.
   Default is `title` because it leaves VIctory's guard state as it was.

**Test (measured, Wine, `target-recorder-tests`):** `rawdump::tests::reports_while_the_heap_and_the_log_are_blocked`:
one thread holds `HeapLock(GetProcessHeap())`, one holds `stderr().lock()`, one is blocked in `vec![..]`; the test
thread then writes a full report (4 threads with stacks) and the test passes in Wine
(`WINEPREFIX=... wine victory_tessera-*.exe rawdump --nocapture`, rc 0).

**Exact next action:** run `TRACK=title ./run-recorder.sh` (default), trigger, and if it stalls wait 30 s, then read
in order: (1) `<trace folder>/watchdog-<pid>.txt`; (2) the log's last lines. If the file has `STALL:` and threads, read
the `locks` line and the stacks of `tessera-rec` and the title submit thread (symbolise the offsets): that names the
wait. If it has `beat:` lines but never `STALL:`, the process did not stall in the recorder's counters (the game is
blocked elsewhere; the beats stop at the freeze time). If it has not even `beat:` lines after the trigger, the
watchdog thread itself did not run: the whole process (or the Wine server) is blocked. If the run with `title`
does not stall and `TRACK=all` does, the guarding of view memory is the trigger.

## What is here

| File | What |
|---|---|
| `victory-recorder.patch` | `diff -ruN` from an earlier private VIctory tree to its recorder copy. 248 KB, source only (regenerated 2026-11-28 evening). Apply with `patch -p1` inside a copy of that base tree. |
| `run-recorder.sh` | Launcher that configures the capture and starts VIctory in a memory-limited scope. |
| `README.md` | This file. |

The patch assumes `<clones>/victory-tessera-recorder` and `<clones>/tessera-public` are siblings.
Its Cargo dependencies use `../../../tessera-public/crates/tessera-proto` from the patched crate
directories. Update those dependency paths if the checkouts live elsewhere.

The recorder launcher requires `TESSERA_WORK` and `TITLE_DIR` as absolute Linux paths, and
`TITLE_EXE` as an absolute Linux path or a file name in `TITLE_DIR`. It uses `$TESSERA_WORK/prefix`
unless `WINEPREFIX` is set. Use `RECORDER_DATA_DIR` to select a save copy and `RECORDER_CACHE_DIR`
to select a cache. The defaults are `$TESSERA_WORK/data-tessera-save` and
`$TESSERA_WORK/cache-recorder`.

## Structure

- `crates/victory-tessera` (platform neutral, tested natively): `Core` (definitions kept from the first call,
  page table, event queue), `Recorder` (begin, execute, present, finish), `Host` (the process: memory reads,
  write trackers, shader bytes), `FileSink`. 14 tests (13 + one measurement), which write traces from made-up objects, lists and
  memory with no D3D device, and check them with `tessera_proto::scan` (the checker of `tessera-trace`).
- `crates/victory-gpu/src/tessera_trace.rs` (Windows, `--features diagnostics`): the hooks' bodies, the trigger,
  the `Host` for the process (`safecopy::copy` for reads, `watch::track` for writes, `shadow::spans` for scope,
  `pipeline::container_bytes` for shaders).
- `crates/victory-gpu/src/list/thin/trace.rs`: the thin stream as tessera records.
- Hook calls, each `#[cfg(all(windows, feature = "diagnostics"))]`: creation sites in `queue.rs`, `list.rs`,
  `resource.rs`, `descriptor.rs`, `query.rs`, `fence.rs`, `root.rs`, `signature.rs`, `pipeline.rs`; `object.rs`
  (release and unimplemented list slots); `descriptor.rs` (view table entries and shapes); `watch.rs` (VIctory's
  own writes, allocations); `victory-hle/src/modules/xmem.rs` (physical pages).
- Without `--features diagnostics` nothing of this is compiled (measured: `cargo xwin check -p victory
  --target x86_64-pc-windows-msvc` finishes with one dead-code warning, for `kernel_watch_counts`, a function
  this patch does not touch; the same check was not run on the original tree).

## The first run (2026-11-28) and what changed

**Measured** (log `poc/runrec-tessera-163334.log`, our lines only; `tessera-trace stats` and `check` of the
partial file): armed 13:33:35Z; trigger 13:34:54Z at present 1297; "capture begins" 13:34:55.3; snapshot
counted 13:34:57.9, written 13:35:03.1 (7,810 ms, 51,930 page entries, 2,868 MiB); the probe's 10-second
report with a 9,038 ms frame at 13:35:04.25, which is printed by a present; then no line at all. The file
stopped growing at 13:35:03 (mtime), 3,302,270,040 bytes, 200 chunks, no Index, 12 `Execute` records, 417
delta page entries in 12 epochs. In the first frame after the snapshot the probe line says 790 kernel
write-watch askings over 41,177 MB; the frame before the trigger said 310 over 2,192 MB (same log, lines at
13:35:04.248 and 13:34:55.210): the recorder's trackers multiplied VIctory's askings.

**Cause: not proven.** What was ruled out by reading and by test, and what is left:

1. *A lock cycle inside the recorder*: none. The recorder takes `out` (the file), then `core`, then `ids`,
   never the other way round, and calls nothing outside while holding `core` or `ids` (read:
   `capture.rs`, `core.rs`; documented at the top of `supervisor.rs`). The hooks on the title's, the relay's
   and the landing threads take `core`/`ids` only. A threaded test drives the core as the hooks do (6
   threads defining, releasing, mapping, noting, queuing, while one thread submits and presents 40 frames):
   it finishes, natively and under Wine (measured, `hooks_on_many_threads_and_the_submitting_thread_never_deadlock`).
2. *A file that stopped growing is not a stopped recorder.* The sink buffered 64 MiB, so after the snapshot
   the file only grew when the buffer filled; the mtime of 13:35:03 says the last flush, not the last step.
   The 12 `Execute` records in the file are what the one flush held. Where the recorder was when the game
   went silent is **unknown**.
3. **Candidate, ranked first [guess]**: a wait inside VIctory's write watch or guards, reached from the
   submitting thread through `Tracked::take` while it held the recorder's locks. Evidence: the askings
   per frame above; 40 askings of 1 ms or more a frame and the longest 112 ms in the same report; 8 GB of
   scope is more view memory than VIctory ever guards at once. No cycle was found by reading `watch.rs`
   (`ASKING` condvar, `GUARDS`, the claims, `MAPPING`); none is excluded either.
4. **Candidate [guess]**: the 9 s stall of the submitting thread upset VIctory's own pacing (relay,
   flights, the async submit line) and the game would stall the same without the recorder. A control (run
   57 with a 9 s sleep in the submitting thread) was not made.
5. **Candidate [guess]**: memory pressure under the launcher's `MemoryMax=24G` scope. Memory use appeared to
   rise during the run. The cgroup counters were not sampled.

**Never-created objects, cause shown by reading**: `CreateList` names its allocator by id; ids come from
`ids`, which is filled after `core.define`, so the allocator was live when the list was made. The checker
names kind 4 = `Allocator` (13 ids, 620 uses). `Core::undefine` removed an allocator's record when the title
released it, and a capture writes only live records, while the list made from it was still alive. Fix:
`Core::retired` keeps the 3-word record of every released allocator, and `begin` writes it with the live ones
(test `an_allocator_released_before_the_capture_is_still_created_for_the_lists_that_name_it`, which fails the
checker without the fix). Other kinds did not show in the checker's output.

### Changes (evening build)

- **Every capture step runs on the recorder's own thread** (`supervisor.rs`: `Supervisor::run`). The title's
  thread waits in 50 ms polls. A watchdog thread reads only atomics (`progress.rs`: step, detail, range, tick
  count, time of the last tick) and, if a step makes no tick for `VICTORY_TESSERA_STALL_S` (20 s), cancels the
  capture: the recorder is off for the rest of the process, the polling thread returns, the game goes on.
  Each sub-step ticks (every 256 blocks counted or written, every run asked, every shader, every 1,024
  definitions), so a long snapshot that moves is not cut, and a single call into VIctory that never returns is.
- **The log names the stuck place**: `tessera WATCHDOG: no progress for N ms ... in "execute: asking the
  trackers (VIctory's write watch)" (detail 17 of 203, range 0x..0x..)`, then VIctory's own stack dump of
  every thread (`victory_loader::dump_stacks`, the code behind `VICTORY_STACKS`) into the log.
- **The trace is closed as cut**: if the stuck step does not hold the file, `close_cut` (a `try_lock`) writes
  the Index and the header flag `FLAG_CUT` (bit 2, unknown bits are ignored by readers; no `CaptureEnd`); if it
  does, the file stays as the last whole submission left it and the step closes it if it ever returns. The sink
  is now flushed and the timeline chunk written after every submission and present, so a file left behind ends
  at the last whole submission, not at the last time a buffer filled.
- **Hooks never wait for ever**: the `core` lock is tried, then polled for up to the stall limit; a hook that
  times out taints the recorder and cancels the capture (and no later capture starts). VIctory's own notes
  (`watch::wrote/landing/landed_beside`) give up after 5 ms and are counted instead (a delta then may hold a
  little of VIctory's own write).
- **Heartbeat**: one line at the start and one at the end of every `Execute` and `Present` in the window
  (elapsed seconds, file size, milliseconds, recordings, KiB of changed pages, pieces left out).
- **Definitions go to a side file** (`defs.rs`, `defs-<pid>.bin` in the trace folder, written by a thread; memory
  keeps 16 bytes per live entry). `begin` reads them back in id order and writes Records chunks of about 8 MB
  as it goes instead of building the whole of them three times over. The file is deleted when the capture ends.
  `VICTORY_TESSERA_DEFS_MEM=1` keeps them in memory as before.
- **After the capture the recorder is off** (`OFF`: every hook returns at once) and its memory is freed.
- Sink buffer 16 MiB (was 64).

### Memory

Before the capture the recorder held, per live object, view and shape, a `Vec<u64>` of its record in a map.
**Measured** by a counting allocator in a unit test, with record sizes made by the real calls and the counts of
the 2026-11-28 trace (84,244 pipelines, 49,873 resources, 97,258 shapes): 57 MiB of heap for 45 MiB of record
words before, 10 MiB after (`cargo test --offline -- --ignored --nocapture --test-threads=1 memory`). The real
trace's record chunks are 84 MB, so the real figure before is **estimated** at 100 to 110 MB and after at about
10 MB plus the 1 MiB buffer. That is small beside the game's 12 GiB: the recorder does not explain the memory
climb reported before the trigger **[unmeasured; the baseline run 57 was not compared]**. Nothing grows
without bound before the trigger: released objects and forgotten views leave the maps; shader containers are
not copied (the recorder keeps the 32-byte hash, VIctory's own table keeps the bytes); `extra` (upload blocks)
fills only from the trigger. During the window: events queue until the next `Execute`, `vwrites` is capped at
a million ranges, `extra` at a million. The snapshot itself needs the 32 MB page and shader buffers and the
scope and page tables (about 16 bytes per mapped 64 KiB block: 237,536 blocks, 4 MB).

## What it records

Armed from the first device call when `VICTORY_TESSERA_TRACE` is set; the capture starts on a trigger.

| Recorded | How | Where |
|---|---|---|
| Objects as created and released: queue, allocator, list, heap, resource (description, how, address, size, clear), descriptor heap (with its address), query heap, fence, root signature (blob), command signature, pipeline (kind, root signature, shader hashes, stream subobjects, the unparsed tail raw, input layout flattened) | creation hooks keep each record until the release | `tessera_trace.rs` |
| Shader containers by BLAKE3 | read from `pipeline.rs` `SHADERS` through a new getter | `pipeline.rs` |
| View table entries and shapes | `DefineView`/`DefineShape` at `descriptor.rs` `entry` and `shape` | `descriptor.rs` |
| Page mappings: allocate, free, map, scatter, unmap, alias, release, placeholder reservation | hooks in `xmem.rs`; page ids are `number >> 4` | `xmem.rs` |
| Every list call of the thin path, in order, per recording | converted at the call on the title's thread | `list/thin/trace.rs` |
| Calls VIctory does not record: root signatures, `SetPixelShaderDepthForceZOrderX`, `RSSetShadingRate`, `OMSetSampleMaskX` (64-bit), `DriverHintX`, `BeginQuery`/`EndQuery`, the groups of enhanced `Barrier`, the kind of each root view, top or bottom of the pipe, `CopyTextureRegionX` and `ResetX` flags, `AllocateFromCommandAllocatorX` with its address, `Unimplemented` slot calls (argument count left 0) | new wrappers in the thin table | `list/thin.rs` |
| Submissions: `Execute` with token and flags of the `2X` form, `Signal`, `Wait`, `Present` (planes at the 72-byte stride), `CopyPageMappings` | at the call, one global sequence number | `queue.rs` |
| Memory: the starting state, then one epoch of changes before each `Execute` that has changes | see below | `victory-tessera` |

Not recorded: the title's CPU-side fence and event waits, frame events, markers, names, GPU writes, query
results, anything VIctory makes itself (host resources, translated shaders). Lists that are not thin record
nothing: the launcher refuses `SAFE=1`.

### Memory

- **Scope** (default, header flag "snapshot complete" clear): the memory ranges of live objects (resources,
  heaps, descriptor heaps, upload blocks of lists), the ranges VIctory holds host copies of
  (`shadow::spans`), and the constant buffer views found whole in descriptor heap memory, each widened to
  64 KiB blocks and cut to blocks that can be read. `VICTORY_TESSERA_SCOPE=all` takes every mapped page and sets
  the flag.
- **Counts first**: mapped pages, scope pages, non-zero pages and 4 KiB pieces, bytes to write are logged
  before the file is written (`VICTORY_TESSERA_PRECOUNT=0` skips the non-zero count and uses the scope size
  as the bound). Over `VICTORY_TESSERA_MAX_GB` (16) the capture is refused with a log line and nothing is
  written (measured: unit test `a_snapshot_over_the_limit_is_refused_and_writes_nothing`).
- **Identity**: physical pages by page number; every other scope block gets a private id with the top bit set
  and a `Reserve` record.
- **Epochs**: before each `Execute` the changes since the previous one are written as a Pages chunk and a
  `MemSync`. Trackers are `watch::track`/`Tracked::take`, VIctory's own consumer interface to its write
  journal (read: `watch.rs:339-357, 1429-1477`), asked once per run of scope ranges (at most
  `VICTORY_TESSERA_MAX_RUNS`, 256). They are primed before the snapshot is copied, so a write that another
  title thread makes during the copy comes again in epoch 1. The other title threads are **not** stopped
  (the spec says the title is stopped; see "Disagreements").
- **Memory that cannot be followed** (not write-watched: VIctory's own allocations such as descriptor heaps
  VIctory allocates itself, `Memory::zeroed`) is compared by a 64-bit hash of each 4 KiB piece at each
  submission, up to `VICTORY_TESSERA_COMPARE_MB` (64) per submission; beyond that it is not followed.
  `// shortcut`: a changed piece with an equal hash is missed.
- **VIctory's own writes** are left out: the hooks in `watch::landing`, `landed_beside` and `wrote` (the
  copy-back of GPU results) collect the written ranges and a delta drops each 4 KiB piece that overlaps one
  (counted in the log). `// shortcut`: a piece that the title also wrote in the same epoch is lost with it.

### Which writes it can and cannot see

Read in `watch.rs`, `titlewrite.rs`, `shadow.rs` (not run):

- **Sees**: title CPU stores to write-watched memory (kernel dirty bits, 4 KiB); stores to physical-page
  view memory (guard faults and `put_beside`, noted per 64 KiB block: a delta of view memory is whole 64 KiB
  blocks, up to 16 times the true change; `watch.rs:1291-1402`); DirectStorage and file reads into title
  memory (`title_memory_written`, `kernel_writing` open the guards and note the pages, `watch.rs:3915-4050`);
  VIctory's own descriptor writes (`put_record`, `titlewrite::put`: these are part of what the title did).
- **Cannot see**: writes to memory that is neither write-watched nor view memory (hash compare covers a
  capped part); writes through a physical page shown at an address outside the scope (the page id is the
  same, so these are seen if any scope address shows the page; otherwise not); changes that happen between a
  tracker ask and the copy of the same piece (the piece is then sent twice or the new bytes come with
  the next epoch); GPU writes (by design).
- **Cost of tracking**: `watch::track` with views asks the kernel and guards view memory that VIctory had
  no host copy of; each first write to such a block then faults into VIctory's handler. This slows the
  title during the capture frames **[unknown, not measured]**.

## Switches

| Variable | Meaning |
|---|---|
| `VICTORY_TESSERA_TRACE=<folder>` | Windows path as VIctory sees it, outside any repository (`ensure_outside_repo`, the same test VIctory's own recorder uses). Arms the recorder. |
| `VICTORY_TESSERA_AT=f<n>` | trigger at present number `n` (counted from the start of the process) |
| file `go` in the folder | trigger; the file is removed when seen |
| `VICTORY_TESSERA_FRAMES` | frames to record (default 3, 1 to 60) |
| `VICTORY_TESSERA_WARMUP` | presents between the trigger and the snapshot (default 2; lists are written down from the trigger, so every list of the first frame was begun while recording was on) |
| `VICTORY_TESSERA_MAX_GB` | refuse a bigger snapshot (16) |
| `VICTORY_TESSERA_SCOPE=victory\|all` | scope (default `victory`) |
| `VICTORY_TESSERA_PRECOUNT=0` | skip the non-zero count |
| `VICTORY_TESSERA_COMPARE_MB`, `_RUN_GAP_KB`, `_MAX_RUNS` | see above (64, 256, 256) |
| `VICTORY_TESSERA_STALL_S` | a capture step with no progress for this many seconds is cancelled and the recorder switches off (20) |
| `VICTORY_TESSERA_DEFS_MEM=1` | keep the definitions in memory, not in the side file |

The launcher sets them from `STALL_S` (default 20) and `DEFS_MEM`.

## What you will see in the log during a capture

A good capture, in this order (`grep tessera` on the log, colours removed): `armed` ... `triggered` ... `the
capture begins; ... stall_s = 20` ... `tessera snapshot: ...` (counts) ... `tessera snapshot written: ...; file N
MiB` ... then for each submission `execute 1 begins` and `execute 1 ended in N ms ...` (about 40 a frame), and
`present 1 begins` / `present 1 ended` ... `tessera trace finished: ...` ... `done; the trace is complete; the
recorder is off`. A hang shows as a `begins` line with no `ended` line, and within `VICTORY_TESSERA_STALL_S`
seconds a line `tessera WATCHDOG: no progress for ...` naming the step and the range, `VIctory: stacks of N
threads` with every thread's frames, `tessera: ... the recorder gives up and the game goes on`, and `the trace
is cut (...) and closed` (or the sentence that the stuck step still holds the file). The game should then
carry on. `tessera WATCHDOG: no execute or present for ... while no recorder step runs` means the game is
stalled outside the recorder (the stacks are dumped; the capture is not cancelled).


## Build

Measured on this machine, 2026-11-28, no game running (`pgrep -f '(diag|release)/victory.exe run'` exits 1):

```
W=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
cd "${TESSERA_CLONES:?set TESSERA_CLONES to the clones directory}/victory-tessera-recorder"
CARGO_HOME=$W/cargo RUSTUP_HOME=$W/rustup XWIN_CACHE_DIR=$W/xwin-cache PATH=$W/cargo/bin:$PATH \
CARGO_TARGET_DIR=$W/target-recorder \
  cargo xwin build --profile diag -p victory --features diagnostics --target x86_64-pc-windows-msvc --offline
```

First build 1 min 8 s (68.5 s wall, 5 min 54 s CPU); rebuild after source edits 38.6 s. No warnings.
Output `<work>/target-recorder/x86_64-pc-windows-msvc/diag/victory.exe`, 15,823,360 bytes.
`--locked` is not used: `Cargo.lock` has two new entries (`victory-tessera`, `tessera-proto`) and no
external crate was added (`--offline` worked from the local registry cache). Native tests (Linux, same
toolchain, own target dir): `cargo test -p victory-tessera --offline`: 14 passed (evening build); the same tests
built with `cargo xwin test --no-run` into `target-recorder-tests` and run with
`WINEPREFIX="$W/prefix" "$W/target-remap/bin/wine" <test exe>`: 14 passed, 1 ignored (measured).

Native test run on VIctory's `victory-gpu` is not possible (Windows only, see `docs/research/03` section 5).

## How to capture at the checkpoint spot

1. `./run-recorder.sh` (refuses if a game runs). It prints the trace folder, `.../tessera-traces/<timestamp>`.
2. Play to the checkpoint spot as usual.
3. `touch <that folder>/go`. The log says `tessera: triggered`, then two presents later `tessera: the capture
   begins`; the title freezes on its submitting thread while the snapshot is counted and written.
4. Wait for `tessera: done; the trace is complete` in the log (`$W/poc/runrec-tessera-<time>.log`).
5. The file is `<folder>/trace-<unix time>.tess`. Check it with `tessera-trace check <file>`.
6. If the log says the capture is refused, the snapshot was above `MAX_GB`: raise it (`MAX_GB=24`) or leave
   the scope as it is, and trigger again in a new run (one capture per process).

## Expected size and stall (estimates)

- **Size** [guess from `docs/trace-format.md` section 4]: file = snapshot + 3 x (calls 1.1 to 2.5 MB + page
  changes up to 41 MB) + shader containers. Snapshot: 1 GB to more than 10 GB **[unknown]**; the log gives
  the counts before anything is written. Shader containers of the live pipelines are not counted in the doc
  (about 3,400 pipelines, 25,985 programs in the archive: **[unknown]** how many bytes). Delta bytes can be
  higher than the doc's 41 MB where view memory is followed in 64 KiB blocks (see above).
- **Stall at the snapshot** [guess]: two reads of the scope (the count and the copy) and one write. At the
  2.4 to 3.4 GB/s per thread that VIctory's bulk copies reach (doc: `docs/knowledge/01`) a scope of 5 GB is
  about 3 s of reading plus the disk write at an **[unknown]** speed; VIctory's own recorder stood still 5.4 s
  for 9 GB, which includes reading the card back (doc: `docs/research/01` section 1). The first run logs
  `definitions`, `counting`, `pages` and `total` milliseconds. Only the submitting thread waits for it; the
  other title threads run (and may hit the stall at their own next submission, which waits for the same lock).
- **Per submission in the three frames** [guess]: 6 to 17 ms a frame for copying the changes (doc, same
  basis), plus the kernel questions of the trackers and the hash compare of untracked memory, which are
  **[unknown]**; the conversion of 50,000 list calls a frame happens on the title's threads and was not
  measured either (the spec put it on VIctory's worker threads; see below).

## What it cannot see, or does wrong on purpose

- Lists begun before the trigger are not recorded; a submission that names one counts it
  (`lists without a recording` in the log) and leaves it out. With `WARMUP=2` this should be none.
- The console's enhanced barrier layout is assumed (16, 64 and 40 bytes for global, texture and buffer
  barriers; pointers replaced by object ids). `// shortcut` in `trace.rs`.
- `Unimplemented` records carry argument count 0 (`object.rs` does not know the layout table's count).
- Resources named by a pointer that no hook saw are written with the null id and counted
  (`unresolved_pointers` in the final log line).
- The fence's GPU address is not kept (0).
- A table entry that VIctory frees (`descriptor.rs forget`) is dropped from the kept definitions but the trace
  has no record to say so inside a capture.
- Placed views (`View::Placed`) name memory by address with no size; that memory is in scope only if a resource,
  a host copy or an upload block covers it.
- Reading title memory goes through `safecopy::copy`; a block that cannot be read is skipped and counted.
- A capture cut short by the end of the process leaves a valid prefix (no index); there is no exit hook.

## The CPU-read census (`VICTORY_TESSERA_READS`): not built

The switch is left out. What the design needs and why the sketch is unsafe in this tree (all **read**, not
run):

1. **The title's kernel calls would fail instead of faulting.** A page made `PAGE_NOACCESS` and then written or
   read by the kernel (a `ReadFile` or DirectStorage read into graphics memory, a `WriteFile` from it) does
   not raise an exception into our handler. VIctory's own comment says the same for read-only guards:
   "the kernel does not fault into our handler: a read cut short, which the title takes for what the file
   holds" (`watch.rs`, above `kernel_writing`, about line 3935). The title reads its files through the console's
   storage-decompression API (doc: `docs/knowledge/04`, section 7) and DirectStorage writes into title
   memory and physical pages (read: `dstorage.rs:1583-1614`). A sampled page that such a read hits would be
   corrupted silently. VIctory avoids this only for ranges it is told about (`kernel_writing`,
   `writing`); it is not told about file writes from, or reads into, memory by other paths.
2. **Handler order and VIctory's guards.** `watch.rs` `install` registers the first vectored handler in the
   process; its `on_write` returns `EXCEPTION_CONTINUE_SEARCH` for a read fault unless `came_back` accepts it
   (`watch.rs:4488-4530`). A census handler would have to be registered before it and would then see every
   access to blocks VIctory guards read-only as well. VIctory also re-protects blocks itself (`guard_for`,
   `publish`), which would overwrite a `NOACCESS` state without knowing it.
3. **The measurement is biased.** The first fault of a page is a read or a write; after a write fault the
   page must be given back write access, so reads that follow the first write are not seen. The result
   would be "read before it was written", not "read".
4. **What would be needed**: an exclusion list of pages that any kernel path touches (needs a hook in the
   file and DirectStorage wrappers for every kernel read and write of title memory, `files.rs:538,573`,
   `dstorage.rs:1583-1614`, and the wait of in-flight IO); a test under Wine with a `ReadFile` into a
   `PROT_NONE` page (`<work>/tools/protect-test` and `fault-test` look related and were not read); a
   re-arm scheme (protect again after N ms) so reads after writes are seen; and a decision on how it
   coexists with VIctory's guards (take the handler's `PROTECTED` bitmaps into account, or sample only memory
   that is neither guarded nor view memory). The kernel's page-idle tracking
   (`/sys/kernel/mm/page_idle`, a sourced Linux interface, not tried here) would not disturb the process at
   all and is the safer route, but it works on host pages and needs the Wine process's pagemap; whether that
   shows the title's own reads separately from VIctory's and Wine's is **[unknown]**.

## Disagreements between `docs/trace-format.md` and VIctory's code

1. **Where the list calls are converted.** Spec section 3.3 and item 12.3 put conversion on VIctory's
   translating threads (`thin.rs:683 translate`). The recorder converts at the call on the title's thread
   (`put`/`put_with`): `translate` does not see the groups of an enhanced barrier, the kind of each root view,
   which sync is top or bottom, or the `ResetX` and `CopyTextureRegionX` flags, because `thin.rs` merges or
   drops them before the stream is written (read: `thin.rs:522, 550, 668`, the table `MINE`). Cost lands on the title's
   threads **[unmeasured]**, but only in the capture window.
2. **"The title is stopped" (spec 3.3, 12.14).** Only the submitting thread waits. Stopping all title threads
   from inside the process (SuspendThread on 58 threads while one may hold the allocator lock our own
   code needs) was judged less safe than priming the trackers before the copy; writes during the copy come
   again in epoch 1.
3. **Spec 12.7(a), "tracks writes only for ranges some host copy covers".** `watch::track` works for any range
   that is write-watched or view memory, copies or not (read: `watch.rs:339-357`). The gap is memory that is
   neither: VIctory's own allocations (`Memory::new` on the Rust allocator, `resource.rs:1060`). Those are
   compared by hash instead.
4. **Spec 12.7(b), "a compare against the recorder's own copy".** Not done for followed memory: the recorder keeps
   no copy of the scope. View memory is therefore sent in 64 KiB blocks, not 4 KiB pieces.
5. **Spec 12.5/12.6 "private memory: emit `Reserve` at allocation".** Done at the snapshot and, in the window,
   at allocation; objects name their memory by address in their creation records, and the private ids are
   given to the scope's unmapped blocks when the capture begins.
6. **Spec 5.3/12.5 puts mapping hooks in `xmem.rs`** (right) and `docs/architecture.md` section 7 says the hook sites are all in the GPU
   crate (wrong, as the spec says); the GPU crate's `watch.rs` already receives the allocation, free and
   placeholder calls and is used for those.
7. `title_memory_placeholder` is also called on placeholder-preserving unmaps (`xmem.rs:1582, 1889`), so the
   `Reserve{Physical}` record comes from the `XMemVirtualAlloc` site instead.
8. The spec's `Present` plane layout names only the first resource; the recorder also reads planes after the
   first at VIctory's retail stride of 72 bytes (`queue.rs` `RetailPlane`, read: a compile-time
   assertion of 72 bytes).

## Self-check (no game)

```
cd victory-tessera-recorder && cargo test -p victory-tessera --offline     # 14 passed, 1 ignored (the measurement)
VICTORY_TESSERA_TEST_OUT=/some/path/made-up.tess cargo test -p victory-tessera --offline
tessera-trace check /some/path/made-up.tess
  -> ok, 13 chunks, 19376 bytes, 3 frames, 3 draws, 2 shaders
tessera-trace stats ...  -> 3 recordings, 24 list records, 9 objects, snapshot 3 page entries (12288 bytes),
                             deltas 1 page entry in 1 later epoch (4096 bytes), 2 views defined
```

The made-up trace holds our own text and bytes only. The third test (`a_complete_snapshot...`), the untracked
memory test, the window test (mapping calls, a new object, a list without a recording) and the refusal test
also pass through the checker.
