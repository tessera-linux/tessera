# 28. The 10 frames a second in the world, the 13.8 GiB of record buffers, and the ledger that will say where a frame goes (2026-11-28)

Labels: **measured** (command or file named), **read-in-code** (file), **guess**. Sections 0–7 record the investigation before
the gameplay baseline. Sections 8–10 give the measured Run A, B and C results. For the earlier investigation, the
evidence is the log `<work>/poc/runceil1-tessera-210259.log` (ANSI stripped; `sh tools/run-summary.sh <log>`),
the sources in this tree, the old layer under `<clones>/<private-tree>/crates/victory-gpu/src` (read only) and
`<work>/NOTES.md`.

## 0. Result in six lines

1. The record-buffer growth is **not the lists**. `Definitions::views` (`backend.rs`) kept one record buffer for every descriptor
   view the title defined, only so that `views.len()` could be the next table index. Fixed: it is a counter now. Test:
   `view_definitions_leave_no_record_memory_behind`.
2. The 10 frames a second are **not explained** by anything read so far. The frame-event wait can only produce them if the title
   makes three waits of one kind in a frame (3 x 33.333 ms = 99.999 ms); the code allows that, nothing measured says it happens.
   `TESSERA_FRAME_EVENTS=instant` decides it in one run.
3. "period 3" is an argument the shim logs and ignores; nothing in this repository says what it is (section 2).
4. A wait-and-time ledger is built in (section 3), one line per 60 presents, plus timing wrappers for the title's own kernel32
   waits. It was run only in self-tests.
5. Memory growth is **cleared as the brake by the log itself** (section 1.4): the rate did not move while private memory went
   from 3 to 18 GiB.
6. Three runs of 3 minutes are asked for in section 6.

## 1. The record buffers

### 1.1 What the log says (measured)

`runceil1` periodic lines (46 of them), read with a short script (presents, executes, `record buffers`, private bytes, the line's
own rate):

| phase | executes a frame | record buffers | growth |
|---|---|---|---|
| menus, presents 60 to 1380 | 2 | 35 to 119 MiB | 0 to 0.1 MiB a frame |
| world, presents 1440 to 2760 | 23 | 482 MiB (1440) to 13,781 MiB (2760) | 9.8 to 11.1 MiB a frame |

dRec/dExecutes was 0.425 to 0.481 MiB in every one of the 33 world lines; dRec/dPresents 9.7 to 11.1 MiB. The private bytes grew by
the same amount (3,427 to 18,153 MiB). Executes a frame went from 2 to 23 at the same lines where the growth began.

### 1.2 Cause (read-in-code, with a test that fails on the old code's behaviour)

`crates/tessera-shim/src/definitions.rs` `emit_view` did, for every `CreateShaderResourceView` and its siblings:

```
let mut record = Records::default();            // empty, grows to 64 words = 512 bytes on its first push
record.push(ObjectId::NULL, &call)?;
state.pending.extend(record.as_slice());         // the copy that goes to the backend
state.views.push(record);                        // kept for ever
```

`state.views` was read in exactly one place: `views.len()` as the new table index (grep of the crate: lines 251 and 264 of the old
file, nothing else). So each view definition kept 512 bytes of buffer plus a 32-byte vector slot, for ever, and the vector never
shrank. A world frame that defines about 19,000 views (**guess** for the count: 10.3 MiB / 544 bytes; the new periodic line prints
the real count) keeps about 10 MiB, which is the measured 9.8 to 11 MiB a frame. The record buffers of the lists were not the
growth: the lists are reused and bounded (1.3).

Not a cause: lists never reset (a `Reset` clears and reuses, `list.rs` `restart`), the allocator `Reset` (does nothing, no state),
the null/counting backend (the facade's `CountingBackend` keeps nothing), `completion` (0 waiting in every line).

### 1.3 Fix and bound

- `Definitions::views: Vec<Records>` became `views_made: u32`. Indices and generations are unchanged (the test decodes the
  token of the 60,000th view: index 59,999, generation 1). The record goes straight into `pending` (no copy).
- A list gives back what a big recording took when it is reset: after `Reset` its buffer keeps at most
  `KEEP_AFTER_RESET_WORDS` = 131,072 words = 1 MiB (`list.rs`). Before, a list that once held 5 MiB kept it. This is a bound I
  added; the measured growth did not come from it.
- **Bound on retained record memory** after the fix: (lists alive x 1 MiB, after their Reset) + the recordings being made now (a
  frame's worth: the bytes recorded a frame, printed in the periodic line) + the definitions buffers (`pending` and `spare`, each at
  most `KEEP_WORDS` = 8 MiB after a batch, 16 MiB together) + 0 for views. 625 lists would be 625 MiB at the very worst; the title's
  list pool in frame 1 was 625 lists of which 225 were reset (stats-trace2.txt, measured), so about 225 MiB at the very worst.
- The periodic line gained `lists alive N (made M, freed K), view definitions made V; recorded last period X KiB/frame, Y
  descriptor views/frame`. If `lists alive` climbs next run, the lists leak too (the title not releasing them); that is not
  expected from the code.
- Tests: `view_definitions_leave_no_record_memory_behind` (20,000 views three times: the third round retains less than 16 Ki
  words more than the second; the old code retained 64 words a view = 1.28 M words), `a_list_gives_back_what_a_big_recording_took_when_it_is_reset`
  (200,000 recorded calls; bytes counted; after Reset at most 1 MiB; released list returns its words). Both use a thread-local
  word count (`backend::THREAD_WORDS`), so other tests do not disturb them.

### 1.4 Does the growth explain the 10 frames a second? Measured: no

The rate column of the same lines: 10.1 /s at 3.4 GiB private (presents 1500), 11.1 at 11.6 GiB (2220), 13.5 at 18.2 GiB (2760).
No trend with memory over a five-fold growth (one run, so one sample). The memory growth began with the world and so did the slow rate, but the rate does
not follow the memory. (The `top` sample and the 0.6 GiB free were taken later than the first slow lines; I do not know when.)
The fix removes 10 MiB of zero-fill a frame (`Vec::resize` touches what it adds); that cost per frame is small against 100 ms
and **unmeasured**.

### 1.5 What it means for the native side (read-in-code, not changed)

A view index is never reused, and the receiving table keeps every `DefineView` for ever, so the native renderer's table grows
about 19,000 entries a frame as well (guess for the count). A bounded design would key the index by descriptor slot and bump the
generation on rewrite, but a token copied by `CopyDescriptors` carries the old generation and would become invalid while the
title still means the copy, so that needs the native side to keep generations alive. Not done; it is a design decision.

## 2. "period 3" and the frame events

### 2.1 What the code does (read-in-code)

`frame.rs` `set_interval(output, length, period, flags)`: `length` is the interval in microseconds (0 means 16,667), `period`
is only logged. `wait(kind, timeout_ms, ...)`: ticks are whole intervals from the clock's start; each event kind (origin 0, vblank
1, flip 2) ends once per tick; a wait ends on the next tick after the last one that kind ended on (`next_tick`), sleeping the
difference, or for a blocking wait that is already late on the tick that passed (`plan_wait`, the port of the old
`VICTORY_LATE_WAITS` change, same code in `victory-gpu/src/frame.rs`). So one wait lasts **at most one interval** (33.333 ms
here), whatever `period` is. The old layer's comment on `period` (`frame.rs:63-65`, an old author's reading, not sourced from
the console documentation, which this tree does not contain): "how many intervals a frame may take to reach the display (pipeline
depth), not part of the rate".

### 2.2 The arithmetic, stated plainly

- The title's table (`vendor/victory-loader/src/frame_rate.rs`): rate 30 on a 60 Hz display gives divisor `min(60/30, 4)` = 2 and
  the interval 33,333 us. The index is **2, not 3**. So "period 3" is not the table index and not the display divisor; where the
  title gets 3 is **not known** (the loader documents only where `length` comes from). **Guess**: three frames in flight
  (triple buffering).
- 33,333 us is also exactly 3 x 11,111 us (a 90 Hz vblank); a 100 Hz model gives 30,000 us, which does not match. This is a
  numeric coincidence until the title's code is read; the log value 33,333 is already the whole interval (the title's table).
- 3 x 33,333 us = **99,999 us = 10.0001 frames a second**, which is the world's rate (9.3 to 11.6 by 30-second bucket,
  measured). Unit test `a_wait_lasts_one_interval_and_k_waits_of_one_kind_in_a_frame_last_k_intervals` checks the arithmetic of
  three same-kind waits in the pacer: 99,999 us.
- Against a constant "period x interval" hold: the same `SetFrameIntervalX` values (log line printed once, 0.009 s after the
  device, before the first Present) were in force in the menus, where the rate was 30.0 /s for most lines and 17.5 to 29.5 at
  worst after the boot (measured; the line at 120 presents shows 7.9). A hold of 3 intervals on every frame would give 10 in the menus too. So **period as a multiplier of the wait
  is contradicted** by the menus. What the log cannot exclude: the title changing `period` later (the old line was only printed on a
  change of the interval; now a change of the period alone is a line too), and the title making three waits of one kind a frame in the
  world only.
- The wait-for-3-waits case is the only way the shim's frame events make 10 a second, and the only thing the ledger needs to say:
  `WaitFrameEventX ... (n calls; origin ..., vblank ..., flip ... calls)`. With n of 3 and the flip kind near 100 ms, the brake is
  ours (or the title's use of it); with n near 1 and about 33 ms it is cleared.

### 2.3 Can the frame-event wait be the brake? Evidence class

**Not established, not excluded.** Read-in-code: possible only through 3 or more same-kind waits in a frame. Measured: the machine
was 56 % idle and no title thread above 32 % of a core, which is what a sleeping wait looks like; also what any other wait looks
like. The old layer ran the same ported logic and showed about 10 a second in the world for reasons stated differently
(NOTES.md run 49 to 57: the submit lane paced the frame; "the title waits at presents 30 to 45 % of a frame"), so a shared cause is
suggested by the coincidence only (**guess**). `TESSERA_FRAME_EVENTS=instant` (below) tests it in one run.

### 2.4 `FRAME_MS`, what it really does (read-in-code)

`VICTORY_FRAME_INTERVAL_MS` is read in two places: (1) `victory-loader::frame_rate::asked_interval_ms` (called from
`victory-app/src/run.rs:189`, only with `--execute`): patches the title's two reads of its frame-rate setting to `round(1000 / ms)`
(0 gives its "no limit" 1000) and a third site, the simulation's step size, so the title's own frame time, interval (which it
passes to `SetFrameIntervalX`) and its own limiter at +0x120530 (a QueryPerformanceCounter wait until
`1000 / trunc(1e6 / frame_us)` ms have passed since the last frame, once a flag is up) follow it; `VICTORY_TITLE_FPS` overrides the
rate, `off` leaves the title. (2) `tessera-shim` `frame.rs` `forced_interval`: the shim's clock ticks at that interval whatever
the title asks (0: no wait at all). The shim and the loader parse the same range (0 to 1000 ms). So yes: the shim honours the same
variable; it is the loader that also changes what the title asks for. At 30 and the default title the title's own limiter, if
its flag is up, also holds a frame to 33 ms: a second source of 33 ms waits that the ledger sees only as `kernel32` waits or as
unaccounted time (it is a busy QPC loop or a Sleep, **not read**).

## 3. The ledger (`crates/tessera-shim/src/ledger.rs`, wrappers in `vendor/victory-gpu-facade/src/waits.rs`)

### 3.1 Design

- Each thread that enters the shim owns a `Local` of atomic counters written only by that thread (a relaxed load and a store, no
  locked instruction, no lock). It is registered once, at the thread's first use, in an append-only list. The presenting thread
  reads all of them at each Present, differences them against its last reading and adds that to the period. A line every 60
  Presents. Cost, **measured** on this machine, native Linux release build, `ledger_cost` (ignored test): `scope(Recording)` plus
  `recorded` 5.0 ns a call; an always-timed scope 43 ns; a free `Tracked` lock 3.4 ns. Under Wine the clock read may cost more
  (**unmeasured**).
- Timed entries: `WaitFrameEventX` (with its event kind), `ScheduleFrameEventX`, `Present`, queue `Signal`, queue `Wait`, the
  blocking `SetEventOnCompletion` (null event), `ExecuteCommandLists(X)`, committed/placed/addressed resource and heap creation
  (the zero-fill is inside), the four pipeline creations (with the BLAKE3 of shader bytes when the backend dedupes; the counting
  backend does not, so there is none in the log: `containers sent 0`), `CopyPageMappingsBatchX` (includes the HLE's page mapper it
  calls), list recording calls (count and bytes exact, time sampled 1 call in 16 and scaled, shown as an estimate), descriptor view
  definitions (the same), and the `WriteProcessMemory` of each bottom-of-pipe write (timed on its own, inside Execute, not added
  twice).
- Only the outermost scope of a thread records time, so nothing is counted twice; nested calls still count.
- Lock contention: every shim mutex on a path the title can hit is a `Tracked<T>` (definitions, submission order, completions, frame
  clock, fence waiters, texture-answers set, memory ring, logger). A free lock costs one `try_lock`; a lock that is not free is
  timed and the wait goes to the lock's counters and to the scope it happened in ("lock wait" in the line). Not wrapped: the
  per-object private-data map (only title calls to SetPrivateData), the diagnostics `SEEN` map of rejected calls, the native
  backend's two small mutexes.
- `timeline::span(name)` (the HLE's own marks) records here by name. **The HLE marks exactly three spans** (read-in-code, grep
  of the vendored crates): `streaming: a request` (dstorage worker threads), `the title's DirectStorage Submit`, `the title's
  XMemMapPhysicalPages`. `Span::next` is not used. They are reported under `HLE spans`.
- The title's waits: the HLE passes `Sleep`, `WaitForSingleObject(Ex)`, `WaitForMultipleObjects(Ex)`, `SignalObjectAndWait`,
  `WaitOnAddress` and `SwitchToThread` through to the host (the HLE's kernel module overrides none of them, only
  `SetThreadPriority`, the library loader calls and exit; read-in-code, `modules/kernel.rs`). The facade wraps those nine at import
  time (`titlewrite::import`, which the HLE calls for every named import in every Windows build) and records each call that can
  block under `kernel32 <name>`. A call with a time-out of 0 is a poll and is passed straight through. `TESSERA_WAIT_LEDGER=0`
  binds the real functions. These appear as `title waits (kernel32, all threads)`. Not seen: critical sections, SRW locks, direct
  ntdll calls, futex waits in Wine, spin loops.

### 3.2 "Unaccounted", defined exactly

`unaccounted = frame - (S + P)`, per frame, averaged over the 60-present period, where `frame` is the wall time from the previous
Present to this one; `S` is the sum, on the **presenting thread only**, of the time of every shim scope except the inner
bottom-of-pipe stores (which are inside Execute); `P` is the sum, on the presenting thread, of every span (the HLE's three and the
title's kernel32 waits). It is the presenting thread's own time in the title's code plus any wait we do not wrap, floored at 0. It
says nothing about other threads. The sampled categories on that thread count with their scaled estimate. The line prints `S` and `P`
separately.

### 3.3 Sample line (self-test `the_line_names_the_waits_sorted_and_says_what_is_unaccounted`, synthetic sleeps of 4 ms, 1 ms and 2 ms in an 8 ms frame; the `|` tail is for the summary tool)

```
tessera-shim: frame ledger: presents=60 at=0.0s; frame 8.0 ms avg (min 8.0, max 8.0); in WaitFrameEventX 4.1 ms (1.0 calls; origin 0.0 ms 0.0 calls, vblank 0.0 ms 0.0 calls, flip 4.1 ms 1.0 calls); Execute 0.2 ms (1.0 calls); HLE spans: the title's XMemMapPhysicalPages 2.1 ms (1.0 calls); title waits (kernel32, all threads): Sleep 1.1 ms (1.0 calls); shim locks waited for: none; on the presenting thread: shim 4.1 ms + spans and waits 3.1 ms; unaccounted (frame time minus the presenting thread's scopes and spans: the title's own work on it, and waits outside us) 0.8 ms | frame=8.00 unaccounted=0.83 ... WaitFrameEventX:flip=4.06 ... span:the_title's_XMemMapPhysicalPages=2.06 wait:Sleep=1.05
```

In a real run the line also carries `Present`, `Signal`, `queue Wait`, `fence wait`, `resource creation`, `pipeline creation`,
`CopyPageMappingsBatchX`, `bottom-of-pipe stores` (when present), then `recording N ms summed over K threads (calls, KiB;
estimate from 1 call in 16)` and `descriptor views ...`, each sorted by time inside its group.

### 3.4 Tool

`sh tools/run-summary.sh <log>` now ends with `FRAME LEDGER`: the averages over the last 600 presents (the last 10 ledger lines), and
with `FROM_S=120 TO_S=300` also over the lines whose shim clock lies in that window; each ledger line is one equally weighted period.
Tested on a synthetic log made from the self-test line (`<scratch>/fake.log`), and on `runceil1` (prints "no frame ledger lines").
`sh tools/run-tessera-boot.sh` no longer `exec`s: when the run ends it prints the summary with the same `FROM_S`/`TO_S`.

## 4. Where the title can block on our side with a cost that does not show as CPU (read-in-code; ranked)

Ranking is by how well a cause can give an idle machine at 10 to 12 frames a second **and** be shared by both layers (the old layer
had the same rate in the world): the GPU layers differ, so the shared parts are the loader, the HLE, the ported `frame.rs`, and the
title. None of this is measured on this build.

1. **The frame events** (`frame.rs`): shared port; sleeps (idle); a 10-a-second brake needs 3 same-kind waits a frame
   (section 2). The ledger line shows the count; `TESSERA_FRAME_EVENTS=instant` clears or proves it.
2. **The title's own waits that we do not see**: its limiter (`frame_rate.rs`, +0x120530, a QPC wait to 33 ms when its flag is
   up), its `Sleep(1)` poll of DirectStorage completions (`dstorage.rs:491`: "the title polls this (entry 0, a `Sleep(1)` loop)"),
   its audio mixer (`runtime.rs:231-233`: "sleeps about 4 ms per 5.3 ms block"), its worker handoffs. The kernel32 wrappers give
   their time and counts by function; the average per `Sleep` call against the 1 ms asked shows oversleeping (item 4).
3. **Page mapping**: `XMemMapPhysicalPages` (span) and `CopyPageMappingsBatchX` (scope) call the HLE's mapper
   (`xmem.rs`, `VICTORY_MAP_THREADS=1` in the launcher: "the caller alone, a page after the other", groups of 64 pages). The old
   notes measured 0.4 to 1.3 ms a call and about 780 calls in a long frame (NOTES.md, run N; guess there: section-view calls via
   wineserver), a "usual frame" at 1 to 10 calls. System time of 11.7 % in the `top` sample is what syscalls look like. The guards
   that made it dearer in the old layer (`xmem.rs:1409-1411`: 100,000 protection changes a second) are stubs here, so it should be
   cheaper than then (**guess**). Both the span and the scope are in the ledger.
4. **Timer resolution under Wine**: `use_console_timers()` calls `timeBeginPeriod(1)` once (`runtime.rs:269`, called from
   `run.rs:222`) and opts out of timer-resolution throttling; nothing else touches it. Whether a `Sleep(1)` under this Wine
   takes 1 or 15.6 ms is not measured here (the HLE has a debug log of it, `audio/capture.rs:52`, off in this build). The ledger
   gives `Sleep` ms per call directly.
5. **DirectStorage file reads, `Io::Handles`** (the default; `dstorage.rs:289-345`): one handle per worker, so reads do not
   serialise; retries sleep 1 to 128 ms on failure only (`:1581`, `:1671`, `:1727`), and a read that fails is logged
   (`dstorage: a read of the file failed`, 0 such lines in `runceil1`, measured with a script). Risk: low unless streaming is the world's limit; the
   `streaming: a request` span shows it.
6. **Audio**: `victory XMA decoder` thread (`audio.rs:710`) runs `pump()` then `park_timeout(2 ms)`: a loop, no block for the
   title. The title reads decoded output; whether it waits for it is **not read**. XAudio2 itself is the host's (pass-through).
   The 14 % thread in `top` is this loop (**guess**). Rank low.
7. **GameInput polling**: a thread sleeping 8 ms (`gameinput.rs:62`, :420) takes the hub's lock; the title's calls take it too.
   Low.
8. **The shim's own locks and sleeps**: all `Tracked`; the Execute path takes `order` and `state` (definitions) once each; the pump
   thread does not exist with the counting backend. `Context.state` is held while a view or resource record is pushed, not
   while a backend works. Low; the ledger prints waits per lock.
9. **Priorities**: `VICTORY_TITLE_PRIORITIES=0` means "the title's thread priorities as the title sets them" (`kernel.rs:417-433`;
   unset or any other value lowers the six idle-priority threads to below normal). With 0, six title threads run at idle priority.
   The old notes measured that priorities do not rise under this Linux (RLIMIT_NICE 0; idle threads become nice 19): such a thread
   can wait for a core only if the cores are busy; they were 56 % idle. Low. `MAP_THREADS=1` is item 3.
10. **Memory pressure**: cleared by section 1.4 as the brake.

## 5. Knobs for A/B (the launcher, no rebuild between)

| launcher variable | sets | what it does |
|---|---|---|
| `FRAME_MS=<ms>` | `VICTORY_FRAME_INTERVAL_MS` | shim clock ticks at it; the loader also patches the title's rate to `round(1000/ms)` and its simulation step (section 2.4). 0: no wait and the title's "no limit"; the game may run faster than real time |
| `FRAME_EVENTS=instant` | `TESSERA_FRAME_EVENTS` | every `WaitFrameEventX` returns S_OK at once on a tick of its own, `ScheduleFrameEventX` is already a no-op; a poll with time-out 0 returns S_OK (real: S_FALSE) |
| `WAIT_LEDGER=0` | `TESSERA_WAIT_LEDGER` | the title's kernel32 waits are not wrapped |
| `ZERO_RESOURCES=0` | `TESSERA_SHIM_ZERO_RESOURCES` | resource memory is not zero-filled (existing switch) |
| `MAP_THREADS=8`, `TITLE_PRIORITIES=1` | `VICTORY_MAP_THREADS`, `VICTORY_TITLE_PRIORITIES` | the two switches the launcher fixed at 1 and 0 |
| `FROM_S`, `TO_S` | (summary only) | the window the summary averages |

The `frame interval` log line now reads `frame interval 33333 us (title asked 33333 us, period 3; period is logged, not used: 3 x 33333
us would be 99999 us; frame events real)`, and says when the clock is forced.

## 6. What to ask the user for (each about 3 minutes, blind, at the checkpoint, nudging the camera now and then so the idle cinematic
does not start; the same spot each time; wait about 60 s after arriving before the window that counts)

Common: `sh tools/build-windows.sh victory` has been done after these changes; `sh tools/run-tessera-boot.sh` with the variables
below; at the end the launcher prints the summary; the window for the numbers is `FROM_S=<60 s after arrival>`.

**Run A (baseline with the ledger; `RUN=ledger1`)**, no other variable. Reading it:
- `WaitFrameEventX` over about 70 ms of a 95 ms frame, with about 3 flip calls: the frame events (or the title's use of them) are the
  brake. Go to run B to confirm.
- `WaitFrameEventX` about 33 ms or less with 1 call: cleared; look at the next biggest line.
- `kernel32 WaitForSingleObject` or `Sleep` large on the summed lines and `unaccounted` small: the title waits on a handle or a
  sleep; its average per `Sleep` call tells whether it oversleeps (near 1 ms is fine; 15 ms is the timer).
- `Execute`, `Present`, `bottom-of-pipe stores` or a lock large: the shim (the stores are one `WriteProcessMemory` each).
- `CopyPageMappingsBatchX` or `the title's XMemMapPhysicalPages` large: page mapping.
- `unaccounted` large (near the frame time) and the machine idle: a wait we do not wrap (critical section, SRW, ntdll, futex) or
  a loop of the title's; go to run C.
- `record buffers` flat in the periodic line (expected: about 100 to 300 MiB, `view definitions made` growing, `lists alive` steady).
  If it grows anyway, the lists leak and the line says by how many.

**Run B (`FRAME_EVENTS=instant RUN=instant1`)**: same spot. Frame time falls well below 60 ms (rate near 25 to 30 or higher): the
frame events are the brake; the next question is which of the three waits and why the title makes them. Rate unchanged within
the 9 to 12 band: frame events are cleared for both layers (the old layer's frame code is the same); the ledger of this run
shows what the title does with the time instead.

**Run C (`FRAME_MS=0 FRAME_EVENTS=instant RUN=nolimit1`)**: the title is given no limit (its limiter and its interval) and nothing
of ours waits. If the rate is still 9 to 12, no pacing is the brake: the title is supply-limited (work it does or waits for, such
as streaming, page mapping, its own threads); the run's ledger and run A's decide which. If the rate rises well above 12, the brake
is the title's own frame-rate logic (its limiter or its 30 setting), not our events. Warning: the title's game time may run at a
different speed with this setting (`frame_rate.rs` header), so the picture of the world may move strangely; that is expected.

Not asked for: any run with the native backend (the null backend is the control here); any build while a run is on.

## 7. Files changed (no vendored HLE, loader or app source was touched)

`crates/tessera-shim/src/ledger.rs` (new), `backend.rs`, `definitions.rs`, `list.rs`, `queue.rs`, `frame.rs`, `completion.rs`,
`device.rs`, `diag.rs`, `log.rs`, `object.rs`, `resources.rs`, `pipelines.rs`, `lib.rs`, `tests.rs`;
`vendor/victory-gpu-facade/src/{timeline,titlewrite,waits,lib}.rs`; `tools/run-summary.sh`, `tools/run-tessera-boot.sh`.
No change to vendored sources is needed. Two optional ones for later, not requested: the HLE could mark more spans (it marks three;
`Sleep` loops in `dstorage.rs`, the mapper's per-call time and the XMA pump would each be one line), and `VICTORY_TIMER_LOG=1`
(title frame time and limiter flag, once a second) exists only in a diagnostics build, which this facade cannot make yet.

## 8. Run A ledger baseline (2026-11-28)

Run A used real frame events, the default 33.333 ms interval and the counting-null backend. The gameplay
workload appeared at roughly 68–72 s on the shim clock, inferred from the jump in draws and dispatches.
The run ended after about three minutes via `wineserver -k` (launcher status 137). The post-run kernel
log check returned 0. The log recorded zero write failures, refusals, exceptions or 30 s stalls.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runledger1-tessera-234741.log"
```

The summary selects periods by their end time. The 13 selected periods span roughly 125–179 s and
average 69.4 ms per frame (14.4 presents/s). A six-second host `vmstat` sample in earlier gameplay
reported 54–63% idle across three two-second intervals.

| Scope | ms per frame | Calls per frame |
|---|---:|---:|
| Shim scopes on the presenting thread | 60.4 | |
| HLE spans and title waits on the presenting thread | 8.9 | |
| Execute, all threads | 49.3 | 28.2 |
| Bottom-of-pipe stores within Execute, all threads | 48.4 | 88 |
| CopyPageMappingsBatchX, all threads | 33.0 | 0.5 |
| WaitFrameEventX, all threads | 10.9 | 2 (one origin, one flip) |

The ledger measured the elapsed time around the same-process `WriteProcessMemory` call in
`crates/tessera-shim/src/queue.rs`. Its 48.4 ms is already included in Execute. The page-mapping
timing includes the HLE mapper. Calls can overlap across threads, so the all-thread totals do not
give the frame-time gain from removing a call. A single flip wait accounts for almost all frame-event
time in this run. Run B will measure the effect of making those calls immediate.

Retained record buffers stayed at 108 MiB in the selected window as the count of view definitions
rose from 14.0 million to 26.5 million. The list count stayed at 625. The final two buckets had roughly
650–680 draws and 1,780 dispatches per frame. The ceiling run had more draws, so the two rates alone
cannot quantify the effect of fixing the leak.

## 9. Run B immediate frame events (2026-11-28)

Run B used `FRAME_EVENTS=instant` with the default title frame-rate setting. The shim logged a 0 us
internal interval and a 33,333 us request from the title. The game ran for about three minutes and
ended via `wineserver -k` (launcher status 137). The post-run kernel log check returned 0. The log
recorded zero write failures, refusals, exceptions or 30 s stalls.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runinstant1-tessera-235313.log"
```

The gameplay workload appeared around 54 s on the shim clock. The startup bucket included a burst
of lightweight presents before gameplay. For comparison with A, the summary selects the 14 periods
ending after 130 s. They span roughly 129–183 s.

| Measurement | Run A | Run B |
|---|---:|---:|
| Presents/s | 14.4 | 15.6 |
| Frame time (ms) | 69.4 | 64.0 |
| Shim scopes on the presenting thread (ms/frame) | 60.4 | 53.2 |
| Bottom-of-pipe stores within Execute, all threads (ms/frame) | 48.4 | 51.5 |
| CopyPageMappingsBatchX, all threads (ms/frame) | 33.0 | 28.5 |
| WaitFrameEventX, all threads (ms/frame) | 10.9 | <0.05 |
| Record buffers at the last report (MiB) | 108 | 140 |

The immediate events still receive one origin call and one flip call per frame. B stayed well below
30 presents/s with those waits effectively gone. The last two full buckets had roughly 1,170–1,200 draws
and 1,740–1,760 dispatches per frame, versus 650–680 draws and about 1,780 dispatches in A. The workload
difference limits how much of the 5.4 ms change can be attributed to the switch. Bottom-of-pipe stores
and page mapping remain the largest timed shim costs across threads. Run C will test the title's own limiter.

## 10. Run C title no-limit (2026-11-29)

Run C used `FRAME_MS=0 FRAME_EVENTS=instant`. The loader reported all three sites patched for the
title's no-limit setting. The shim reported a forced 0 us interval and immediate frame events.
The draw and dispatch counts indicate gameplay first appeared around 79 s, briefly fell to 1–2 draws
and zero dispatches per present, and recovered around 106 s. C ran about 4 minutes 50 seconds before
`wineserver -k` stopped it (launcher status 137). The post-run kernel log check returned 0. The log
recorded zero write failures, refusals, exceptions or 30 s stalls.

```sh
FROM_S=170 sh tools/run-summary.sh "<work>/poc/runnolimit1-tessera-235805.log"
```

The 31 selected periods span roughly 169–288 s and average 64.2 ms per frame (15.6 presents/s).
Late buckets had roughly 2,190–2,290 draws and 1,725–1,755 dispatches per frame. B averaged 64.0 ms per
frame with about half as many draws, so the comparison leaves the exact effect of the title-rate patch
open. The no-limit configuration still fell well short of 30 presents/s in settled gameplay.

| Scope | ms per frame | Calls per frame |
|---|---:|---:|
| Shim scopes on the presenting thread | 55.8 | |
| HLE spans and title waits on the presenting thread | 8.3 | |
| Bottom-of-pipe stores within Execute, all threads | 54.0 | 88 |
| CopyPageMappingsBatchX, all threads | 26.4 | 0.4 |
| WaitFrameEventX, all threads | <0.05 | 2 |

The 88 bottom-of-pipe stores appeared in all three runs. In C their summed duration was about 0.61 ms
per call. This measures the scope around same-process `WriteProcessMemory`, including any time the
thread spent off CPU. The ledger's per-call categories are summed across threads. A standalone Wine
benchmark and per-thread totals can establish how much a faster store could recover while keeping
the writes and their failure behavior.

## 11. Standalone Wine write benchmark (2026-11-29)

The benchmark uses the installed Wine 11.20 with the `target-remap` server and a temporary prefix.
It writes to ordinary writable pages in its own process. Each latency sample is one batch of 88
writes of the same width, divided by 88. Each condition has 240 batches per width. A second thread
mapped and unmapped a separate section 42,940 times in the churn phase.

| Path | Idle p50 (µs/write) | Churn p50 (µs/write) | Churn p95 (µs/write) |
|---|---:|---:|---:|
| `WriteProcessMemory` | 10.0–10.1 | 34.0 | 39.5–39.7 |
| `process_vm_writev` via the Wine Unix library | 1.03–1.04 | 1.52 | 2.08–2.33 |
| Native-width store guarded by Windows SEH | 0.0023 | 0.0023–0.0045 | 0.0034–0.0057 |

Ranges give the two widths. All three paths delivered all 200 values per width to a polling reader
without an unexpected value in this test. Both memory APIs wrote the writable prefix of a
cross-page request and reported a short count. The guarded candidate rejected the unaligned
request with zero bytes changed. Read-only and decommitted aligned destinations returned failure
for all paths. All paths wrote the full value after recommit. Polling observed no tearing in these
samples. The syscall still lacks an atomicity guarantee.

The first optimized PE build lost its SEH handler for the faulting store instructions and crashed
on the read-only test. The build script enables asynchronous exceptions explicitly. The optimized
binary then passed both fault cases and the full benchmark. Keep those fault cases in verification
for any guarded store integrated into the title path.

A median batch of 88 baseline writes under synthetic churn took about 3 ms. Run C measured 54 ms
per frame summed across threads in-game. The benchmark confirms the relative cost under synthetic
churn. The title's additional delay and how much of it is on the critical path remain unmeasured.
The ledger now emits separate presenting-thread costs and call counts for `Execute`,
bottom-of-pipe stores and `CopyPageMappingsBatchX`. Older logs still show the all-thread rows.

To reproduce from the repository root:

```sh
sh crates/tessera-shim/tests/wine/build_store_bench.sh
bench_prefix=$(mktemp -d /tmp/tessera-store-wine.XXXXXX)
WINEPREFIX="$bench_prefix" DISPLAY= WAYLAND_DISPLAY= WINEDEBUG=-all \
  WINEDLLOVERRIDES=winemenubuilder.exe=d timeout 80s \
  "<work>/target-remap/bin/wine" \
  "$PWD/target/wine-store-bench/store_bench.exe"
```

## 12. Presenting-thread baseline (2026-11-29)

Run `storethread1` used Run A's real frame events, the 33.333 ms interval and the counting-null
backend. The draw and dispatch counts show the gameplay workload starting around 65 s. The last
two buckets show about 668–685 draws and 1,766–1,772 dispatches per frame, close to Run A.
The automatic timer stopped the run via `wineserver -k` after three minutes. The kernel log
check returned 0. The game log recorded zero write failures, refusals, exceptions or 30 s stalls.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runstorethread1-tessera-002648.log"
```

The 10 selected periods cover 600 presents from about 126 to 177 s on the shim clock. They average
84.6 ms per frame or 11.8 presents/s.

| Scope | Presenting thread (ms/frame) | All threads (ms/frame) |
|---|---:|---:|
| Execute | 67.27 | 67.27 |
| Bottom-of-pipe stores within Execute | 66.40 | 66.40 |
| CopyPageMappingsBatchX | 0.00 | 39.80 |

All 88 stores per frame were on the presenting thread. The store scope accounted for about 78%
of average frame time. The nine periods before the final slow one averaged 54–76 ms per frame
in stores. The final period averaged 99.3 ms in stores out of 163.9 ms. The page-mapping scope
ran on other threads in all ten periods. It may still contribute through contention. A
six-second host `vmstat` sample earlier in gameplay showed 47–53% idle.

The first optimization target is the bottom-of-pipe store path. Implement an opt-in guarded
native-width store for known writable data with valid alignment and lifetime. Keep
`WriteProcessMemory` for destinations outside those conditions. Validate faults, ordering and
timestamp values in both immediate and deferred completion. Then compare the same null workload
with the faster path enabled. The measured 66.4 ms is elapsed time in the call. The in-game gain
depends on how much disappears when the write path changes and on the other work that can
become the next bottleneck.

## 13. Guarded write path (2026-11-29)

The x64 Windows shim now has an opt-in guarded store. It checks the destination with
`VirtualQuery` on each write. A naturally aligned 4- or 8-byte destination wholly inside
committed `PAGE_READWRITE` private or mapped memory uses a native-width interlocked
exchange. Windows structured exception handling contains access violations and in-page
errors at the exchange. The shim uses `WriteProcessMemory` when the check or guarded
exchange fails, and uses it for every store by default. The title is still responsible
for keeping a queued write's destination alive until completion.

Both immediate execution and deferred completion use the same store code. Existing timestamp
resolution and record order apply to both. The periodic line and run summary show cumulative
successful guarded writes and `WriteProcessMemory` attempts. Use them with the frame ledger
to check how much of the workload took the new path.

Measured under Wine 11.20 in the optimized Windows shim tests, with the switch off and on:

- The guarded helper rejected executable, guard and read-only pages, plus unaligned and
  cross-page addresses. The test called the underlying exchange directly on a read-only
  page and a decommitted page. Both faults returned safely. Recommitting restored writes.
- Both completion paths wrote the expected values in order and used timestamps at
  completion. The opt-in mode sent four aligned writes through the guarded path and one
  unaligned write through `WriteProcessMemory` in each completion case. The default mode
  sent all five through `WriteProcessMemory`.

`sh tools/build-windows.sh shim-tests` builds the optimized test executable. Run its
`windows_bottom_of_pipe` tests serially under Wine, with
`TESSERA_SHIM_GUARDED_BOP_WRITES=0` and `=1` in separate temporary prefixes.
`sh tools/build-windows.sh victory` also passed.

First title check with the user's `go`: use `RUN=guarded1 GUARDED_BOP_WRITES=1 DATA=data-tessera-save`
with the null launcher. Use the normal three-minute timer and Run A's pacing settings.
Check the guarded count and any failures, and report settled draw and dispatch counts
with the rate. Compare the write scope and rate on matched workloads and repeat the
comparison before attributing a rate difference to the switch. The per-write
`VirtualQuery` cost and frame-time gain are still to be measured in the title.

## 14. First guarded title run (2026-11-29)

Run `guarded1` used the copied save, the counting-null backend, real frame events at
33.333 ms and `GUARDED_BOP_WRITES=1`. The heavier draw and dispatch workload first appeared
around 58 s. The three-minute timer stopped the game through Wine. The kernel log check
returned 0, and the game log recorded zero write failures, refusals, exceptions, or 30 s stalls.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runguarded1-tessera-004225.log"
```

The 15 selected periods cover 900 presents, from presents 2,700 to 3,600 (126.0 to 177.8 s).
The rate was **17.4 presents/s at 1,472.8 draws and 1,776.2 dispatches per frame**, using
the record counter deltas at those same boundaries. Mean frame time was 57.5 ms.

- All 79,200 writes in this window used the guarded path. The whole run recorded 207,133
  guarded writes and zero `WriteProcessMemory` attempts through the last report.
- The write scope averaged 45.95 ms per frame for 88 calls, about 522 µs per call. All of
  that measured time was on the presenting thread. It includes `VirtualQuery`, the
  interlocked exchange and time spent off CPU. The current ledger gives their combined cost.
- `CopyPageMappingsBatchX` averaged 25.89 ms/frame across other threads. Shim frame waits
  averaged 4.97 ms/frame.

The draw workload differs from the earlier controls. Use an overlapping draw and dispatch
workload and a repeat before attributing an FPS change to the switch. The guarded path's
coverage is established for this run, and the write scope still exceeds the 33.3 ms frame
budget by itself. Add separate timings for the protection query and the interlocked exchange
before choosing how to reduce the remainder.

## 15. Guarded write phase timings (2026-11-29)

The Windows build now reports the `VirtualQuery` and range check separately from the
guarded exchange. Both are nested in the existing bottom-of-pipe store scope. The fixed
summary shows their time and call count across all threads and on the presenting thread.
It displays short phases even when their time rounds to zero. The presenting-thread
shim total counts the enclosing scope once.

The 75 Linux shim tests passed. The three optimized Windows timing, guarded fault,
and completion tests passed under Wine with the guarded switch off and on. Summary
fixtures verified both rows and compatibility with the earlier guarded-run log.
The title executable was rebuilt.

For the next test, use the copied save, the same pacing settings and
`GUARDED_BOP_WRITES=1`. The two phase totals measure elapsed time, including any time
the thread spends off CPU. If the protection check dominates, prioritize investigating
the cost of the per-write query. Keep the guarded and fallback counts alongside the
timings. Compare frame rates only across repeated runs with matching draw and dispatch
workloads.

## 16. Guarded repeat and protection query cost (2026-11-29)

Run `guarded2` used the same guarded switch, copied save, real 33.333 ms frame events and
counting-null backend as `guarded1`. The three-minute timer stopped the game through Wine.
The kernel log check returned 0. The game log recorded zero write failures, refusals,
exceptions or 30 s stalls.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runguarded2-tessera-005329.log"
```

The 14 selected periods cover 840 presents from 2,880 to 3,720 (127.5–178.8 s on the shim
clock). The rate was **16.4 presents/s at 1,389.4 draws and 1,744.7 dispatches per frame**.
Mean frame time was 61.1 ms. Record counter deltas use the same present boundaries.

| Scope | Presenting thread (ms/frame) | Calls/frame |
|---|---:|---:|
| Bottom-of-pipe writes | 40.40 | 88.8 |
| Protection query and range check | 40.35 | 88.8 |
| Guarded interlocked exchange | 0.01 | 88.8 |

The window contained 74,552 guarded writes. The run reported 215,729 guarded writes
and zero `WriteProcessMemory` attempts through its last report. The protection check
accounts for over 99% of elapsed time in the write scope, including any time the
thread was off CPU. The draw and dispatch mix changed during the run and differed
from the controls. The phase breakdown locates the cost within this run. The guarded
switch's effect on FPS still needs a matched comparison.

Next, identify the allocations that cover the recurring write addresses. Use verified
writable ownership and lifetime information to avoid repeated protection queries for
covered ranges. Account for frees, protection changes, remaps and writes at deferred
completion. Keep the guarded exchange and the existing checks for other destinations.
The earlier capture found 46 write addresses in four 64 KiB slots. Confirm them through
live allocation provenance before treating any address as eligible.
[Capture notes](13-samplers-and-raw-slots.md#3-write3264bitvaluebottomofpipex-to-unmapped-pages)

## 17. Query cache for guarded bottom-of-pipe stores (2026-11-29)

Built, opt-in, not yet run in the title. Switch `TESSERA_SHIM_BOP_QUERY_CACHE=1` (launcher `BOP_QUERY_CACHE=1`); it
only acts with `GUARDED_BOP_WRITES=1`. Code: `crates/tessera-shim/src/bop_cache.rs` (table), `bottom_store.rs`
(`try_cached`), `bottom_store.c` (`tessera_store_writable_region`), `hooks::title_memory_changed`, and the notice
stubs in `vendor/victory-gpu-facade/src/memory_notices.rs`.

### What can change a destination (read from the code, not measured)

- **Title `VirtualFree`** (decommit and release) is the HLE's `title_virtual_free` in `xmem.rs`; it calls
  `title_memory_freed(at, size)`, size 0 for a release. Not called when the flags only split or join placeholders.
- **`XMemVirtualAlloc`** calls `title_memory_allocated` (a commit over existing memory can change protection) and
  `title_memory_placeholder`, `title_memory_replacing_placeholder`.
- **`XMemMapPhysicalPages`, the scatter form and the page mapper behind `CopyPageMappingsBatchX`** go through
  `unmap`, `change` and `map`: `title_memory_unmapping`, `_splitting`, `_placeholder`, `_replacing_placeholder` per view
  or per 64 KiB page, then map a new view `PAGE_READWRITE`. In between the page is a placeholder and a store faults.
- **Not announced:** `XMemFreeDefault` of 32-bit memory calls `VirtualFree` directly. Every other kernel32 memory call
  the title makes (`VirtualProtect`, `VirtualAlloc`, `MapViewOfFile`, ...) passes to the host with no hook in the
  vendored HLE (only `VirtualFree` is exported by the xmem module). The shim cannot see those.
- **Deferred completion** applies the writes when the queue completes them, so the check happens at write time, not at
  record time; notices that arrive in between have already acted.

### Design

A direct-mapped table of 64 entries, one per 64 KiB slot, each holding the part of the slot inside the uniform
region the first `VirtualQuery` returned. A lookup is a hash, a compare and a mutex. The exchange stays SEH-guarded
on every store, hit or miss; the entry is stored only after that first exchange worked.

- Notices drop every entry overlapping the range (length 0 drops all). A query in flight when an overlapping notice
  arrives is marked and not stored (so a query that saw memory before an unmap cannot fill the table after it).
- A fault through an entry drops its slot and returns false: the caller uses `WriteProcessMemory`, as after a failed
  query. This covers the unannounced changes above.
- A change to another still-writable protection (`PAGE_EXECUTE_READWRITE`, ...) behind an entry lets the store
  through, which `WriteProcessMemory` would also do.
- `PAGE_GUARD` was added to the exception filter. Under Wine 11.20 a store to a `PAGE_READWRITE|PAGE_GUARD` page
  went through without an exception in these tests (measured, below), so on Wine the filter is not exercised for it.
- Order, timestamps and the two completion paths are unchanged: only the validity check differs.

Counters in the periodic line: `bop_cache_hits`, `bop_cache_misses` (queries made), `bop_cache_invalidations`
(entries dropped by notices or faults), `bop_cache_notices` (notice calls received), and per cache-filling query
`bop_region_count`, `bop_region_min_mib`, `bop_region_max_mib` (the `RegionSize` it returned, aggregates only). The
run summary prints both. The `guarded store VirtualQuery` ledger row now times only the queries made.

How often the events happen: measured in `runguarded2` (ledger line at presents=3720): `XMemMapPhysicalPages` 29.1
calls per frame, `CopyPageMappingsBatchX` 0.3 per frame. Frees and per-page notices per frame are not in any
existing log; the notice counter will give them. Unmeasured: how many of those notices overlap the written slots.
If most do, the table is dropped each frame and hits will be few.

### Verification (measured)

- `cargo test -p tessera-shim`: 83 passed, 1 ignored (8 new table tests: stale tags, slot clipping, overlap,
  release-all, in-flight query not stored, collisions).
- `sh tools/build-windows.sh shim-tests`, then the executable under Wine as in section 11 (temporary prefix,
  `target-remap/bin/wine`, `timeout 120s`), `windows_bottom_of_pipe --test-threads=1 --nocapture`, three times:
  `TESSERA_SHIM_GUARDED_BOP_WRITES=0 TESSERA_SHIM_BOP_QUERY_CACHE=0`, `=1 =0`, `=1 =1`. Each: 5 passed, 0 failed.
  New cases: entry then read-only, guard, decommit, free and re-allocate (no notice: contained fault, fallback,
  value unchanged, later writes work); the same with a notice (entry dropped, one re-query); `write()` order and
  fallback counter after a protection change; the completion test also checks every guarded store used the cache.
  Measured on Wine: the guard-page store went through (no exception).
- `sh tools/build-windows.sh shim` and `victory` finished; `sh tools/policy-check.sh` printed `policy: clean`.

### Run for the comparison (needs the user's go)

```sh
RUN=bopcache1 DATA=data-tessera-save GUARDED_BOP_WRITES=1 BOP_QUERY_CACHE=1 sh tools/run-tessera-boot.sh
FROM_S=130 sh tools/run-summary.sh <log>
```

Same pacing options as `guarded2`. Compare only at matching draws and dispatches per frame. The cache is wrong or
useless if `write_failures` is above 0 or `wpm_stores` is above 0 with the cache on (guarded2 had 0 and 0), if
misses per frame stay near 88, or if the `guarded store VirtualQuery` row stays near 40 ms. `bop_region_max_mib`
decides whether the region scan (`29-virtualquery-cost.md`: query cost linear in the distance to the end of the uniform region) explains the
455 us.

## 18. First run with the query cache (2026-11-29)

Run `bopcache1` used the copied save, the counting-null backend, real frame events at 33.333 ms,
`GUARDED_BOP_WRITES=1 BOP_QUERY_CACHE=1`, and the view index off. Claude launched it and ended it
through the Wine server after about 3 minutes 30 seconds (launcher status 137). The kernel log check
returned 0. The log recorded zero write failures, refusals, exceptions or 30 s stalls. One run.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runbopcache1-tessera-011009.log"
```

| Measurement | `guarded2` (no cache) | `bopcache1` (cache) |
|---|---:|---:|
| Window | 127.5–178.8 s | 128–214 s |
| Frame time (ms) | 61.1 | 38.7 |
| Presents/s | 16.4 | 25.8 |
| Draws / dispatches per frame | 1,389 / 1,745 | about 1,400–1,510 / 1,780–2,240 by bucket |
| Bottom-of-pipe stores, presenting thread (ms/frame) | 40.40 | 0.03 |
| CopyPageMappingsBatchX, other threads (ms/frame) | 30.1 | 19.3 |
| WaitFrameEventX flip wait (ms/frame) | not in this table's source | 29.6 |

By 30 s bucket the rate was 18.2 (120–150 s, with more streaming-request time), 28.3, 27.0 and 29.4
presents/s. The last 600 presents (194–214 s) averaged 33.6 ms per frame, 29.8 presents/s, of which
30.3 ms was the flip wait of the frame event: in that window the frame is held by the 33.333 ms
pacing interval and the presenting thread's other shim time is under 2 ms.

Cache counters over the whole run: 354,191 hits, 4 queries, 0 entries dropped, 0
`WriteProcessMemory` attempts, 399,276 memory notices received. None of the notices overlapped a
cached slot. The four cache-filling queries returned uniform regions of 0.062 to 1,106.5 MiB.
At the scan rate measured in note 29 (about 14.7 µs per GiB) a 1.1 GiB region costs about 16 µs per
query, so the region scan does not account for the 455 µs per query measured in `guarded2`. What
made each query that slow in the title is unmeasured; a guess is waiting for Wine's memory-map lock,
which the mapping calls on other threads also take.

Not established by one run: the size of the gain (the scene is not controlled in a blind run),
and whether the rate holds over a longer session or in heavier scenes. Repeat before relying on it.

## 19. Repeat of the query-cache run (2026-11-29)

Run `bopcache2` used the settings of `bopcache1`. Claude ended it through the Wine server after about
3 minutes 45 seconds (launcher status 137). The kernel log check returned 0. Zero write failures,
refusals, exceptions or 30 s stalls.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runbopcache2-tessera-011519.log"
```

| Measurement | `bopcache1` | `bopcache2` |
|---|---:|---:|
| Frame time from 130 s (ms) | 38.7 | 40.9 |
| Presents/s from 130 s | 25.8 | 24.4 |
| Presents/s by 30 s bucket from 120 s | 18.2, 28.3, 27.0, 29.4 | 27.2, 16.4, 29.9, 29.7 |
| Draws per frame by bucket from 120 s | 1,509, 1,512, 1,407, 1,422 | 1,736, 933, 1,052, 1,052 |
| Dispatches per frame by bucket from 120 s | 2,192, 2,241, 1,791, 1,783 | 1,687, 1,680, 1,515, 1,514 |
| Last 600 presents: frame / flip wait (ms) | 33.6 / 30.3 | 33.6 / 30.5 |
| Stores on the presenting thread (ms/frame) | 0.03 | 0.03 |
| Cache hits / queries / dropped / fallbacks | 354,191 / 4 / 0 / 0 | 339,647 / 4 / 0 / 0 |

Both runs end held by the 33.333 ms frame-event wait, and both have one 30 s bucket at 16 to 18
presents/s. In `bopcache2` that bucket has fewer draws per frame than its neighbours, so draw count
does not explain it; its cause is unmeasured (the 130 s window shows more time in title waits and
spans on the presenting thread, 9.2 ms against 1.6 ms in the last 600 presents).

## 20. Query cache with both pacing bypasses (2026-11-29)

Run `bopcache3` used `GUARDED_BOP_WRITES=1 BOP_QUERY_CACHE=1 FRAME_MS=0 FRAME_EVENTS=instant`, the copied
save and the counting-null backend. Claude ended it through the Wine server after about 3 minutes
45 seconds (launcher status 137). The kernel log check returned 0. Zero write failures, refusals,
exceptions or 30 s stalls. One run.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runbopcache3-tessera-011953.log"
```

| Measurement | Run C (no cache, same pacing) | `bopcache3` |
|---|---:|---:|
| Frame time from the settled window (ms) | 64.2 | 24.9 |
| Presents/s | 15.6 | 40.2 |
| Presents/s by 30 s bucket from 90 s | | 38.5, 41.4, 37.8, 38.5, 42.6 |
| Draws / dispatches per frame | 2,190–2,290 / 1,725–1,755 | 1,337–1,595 / 1,643–1,721 |
| Presenting thread: shim scopes (ms/frame) | 55.8 | 2.3 |
| Presenting thread: HLE spans and title waits (ms/frame) | 8.3 | 22.5 |

With nothing drawn and no pacing, the title's frame at this place takes about 25 ms, of which
2.3 ms is in shim scopes on the presenting thread. The other 22.5 ms is in spans and title waits on
that thread; the summary prints them only as a sum, so which wait holds the frame is unmeasured
(note 30 proposes printing the presenting thread's spans by name). No 30 s bucket fell to the
16 to 18 presents/s seen once in each of `bopcache1` and `bopcache2`.

The margin under a 33.333 ms frame is about 8 ms in this run, if the title's own 25 ms does not
shrink when other work is added. Run C had more draws per frame, so the two columns are not a
matched comparison.

## 21. The presenting thread by name (2026-11-29, built, not yet run in the title)

Question for the next three-minute run: what is the presenting thread waiting on, by name, and what differs in a slow 30 s
bucket from its neighbours. Nothing here has been measured in the title; the code is covered by unit tests (21.4).

### 21.1 What the ledger line now carries (read-in-code: `crates/tessera-shim/src/ledger.rs`, `Frames::line`)

- Per presenting thread and per 60-present period, each span by name and each kernel32 wait by kind, in ms per frame and calls
  per frame. Keys after the ` | `: `present_thread:span:<name>` (the HLE's spans) and `present_thread:wait:<kind>` (the facade's
  wrappers), each with a `#` twin for calls. `spans_on_presenting_thread` stays the sum of the same figures. The human part of the
  line prints the same list after "on the presenting thread by name".
- `present_thread:polls` and `#`: calls with a time-out of 0 (or `Sleep(0)`) on the presenting thread, and their time. They were
  not counted before (they are passed through). They are in no span, so `unaccounted` does not change.
- What each wait waited on, presenting thread only: `present_thread:waitdetail:<kind>:<handle>:<class>` with a `#` twin, the top 6
  by time in each period (entries past 64 per period are summed in `waitdetail:other`). `<handle>` is `h<n>`, the order in which
  the presenting thread first met a handle value in this run (stable across periods), or `none` for `Sleep`. `<class>` is
  `zero`, `finite` or `infinite` for waits (by time-out); for `Sleep` the requested duration: `sleep0`, `sleep1ms`,
  `sleep2-4ms`, `sleep5-16ms`, `sleep17-33ms`, `sleep34ms+`. A wait on several handles is keyed by the first handle and the count
  (`handle_count:h<n>`). For `WaitOnAddress` the key is the address; for `SignalObjectAndWait` the handle waited on.
  `handle_value:h<n>` is the raw handle value: it stays in logs outside the tree, not in docs.
- Cost on other threads (read-in-code, `vendor/victory-gpu-facade/src/waits.rs`): `on_presenter()` is one relaxed load of a
  global and, once a presenter is known, one thread-local read and a compare. The clock read for polls and the table are used on
  the presenting thread only. The nanoseconds per wait on other threads are NOT measured.

### 21.2 How to read it

- `sh tools/run-summary.sh <log>` prints, for the last 600 presents and for the `FROM_S`/`TO_S` window: the presenting thread's
  spans and waits by name, the polls row, the wait detail rows and the handle values of the last line that named them. Then, for
  each 30 s bucket of the shim clock: frame time, `spans+waits`, and the three largest named spans or waits. Put the slow bucket
  beside its neighbours: a name whose ms per frame rises there is the candidate; one that stays flat is not.
- A detail row is a lower bound (top 6 per period). A handle index says "the same handle again", not what it is; naming the
  object needs another step (unmeasured).
- Old logs (no `present_thread:span:` keys) print "none in these lines" and the rest is unchanged (run on
  `runbopcache3-tessera-011953.log` and `runguarded2-tessera-005329.log`).

### 21.3 Item "Code, 2" of note 30 section 6 (waits for `PHYSICAL` and the `SHOWN` write lock)

Not done: it needs an edit of `vendor/victory-hle/src/modules/xmem.rs`, which stays a byte-identical copy. `physical()`
(`xmem.rs:609`) and the `SHOWN.write()` at `xmem.rs:552` would each `try_lock` first and, on failure, time the wait as
`timeline::span("xmem PHYSICAL wait")` / `("xmem SHOWN wait")` (`try_write` for `SHOWN`). Those spans reach this ledger unchanged,
per thread, and would show up in the new presenting-thread rows with no more code. Without the edit: the span `the title's
XMemMapPhysicalPages` includes its wait for `PHYSICAL`, and it is now printed for the presenting thread by name.

### 21.4 Tests

- `cargo test -p tessera-shim --offline`: 85 passed, 0 failed, 1 ignored (two new tests: detail by handle and class on the
  presenting thread only; bounded table).
- `cargo test -p victory-gpu --offline`: 1 passed (the wrapper test now checks the detail too).
- `sh tools/build-windows.sh shim` and `victory`: finished.
- `windows_bottom_of_pipe` under Wine, temporary prefix, `TESSERA_SHIM_GUARDED_BOP_WRITES=1 TESSERA_SHIM_BOP_QUERY_CACHE=1`:
  5 passed.

### 21.5 Next run

Pacing on and pacing off, both with the cache; compare the slow bucket's top three with its neighbours' in the bucket table.

## 22. Pacing off with the view index on, and the presenting thread's waits by name (2026-11-29)

Run `wait1` used the launcher defaults (guarded store and query cache on) with
`VIEW_INDEX=1 FRAME_MS=0 FRAME_EVENTS=instant`, the copied save and the counting-null backend. The
log's first line reads `VICTORY_WINE_VIEW_INDEX=1`. Claude ended it through the Wine server after
about 3 minutes 45 seconds (launcher status 137). The kernel log check returned 0. Zero write
failures, refusals, exceptions or 30 s stalls. One run.

```sh
FROM_S=130 sh tools/run-summary.sh "<work>/poc/runwait1-tessera-013709.log"
```

| Measurement | `bopcache3` (index off) | `wait1` (index on) |
|---|---:|---:|
| Frame time from 130 s (ms) | 24.9 | 18.6 |
| Presents/s by 30 s bucket in gameplay | 38.5, 41.4, 37.8, 38.5, 42.6 | 56.4, 55.9, 53.6, 54.4, 55.2, 52.4 |
| Draws per frame | 1,337–1,595 | 678–808 |
| Dispatches per frame | 1,643–1,721 | 1,791–1,822 |
| `CopyPageMappingsBatchX`, all threads (ms/frame; calls/frame) | 11.39; 0.1 | 1.25; 0.4 |
| The title's `XMemMapPhysicalPages` span (ms/frame; calls/frame) | 12.75; 4.1 | 1.35; 38.5 |
| Presenting thread: shim scopes (ms/frame) | 2.3 | 1.6 |
| Presenting thread: spans and title waits (ms/frame) | 22.5 | 16.9 |

Three things differ between the columns, so the frame-time difference is not attributed: the view
index, the draw count (about half in `wait1`; the scene is not controlled in a blind run), and free
memory (about 10 GiB of leftover test prefixes in the tmpfs `/tmp` were removed before `wait1`).
What the mapping rows show on their own: time per call fell from about 114 ms to about 3 ms for
`CopyPageMappingsBatchX` and from about 3.1 ms to about 0.035 ms for `XMemMapPhysicalPages`, with
more calls per frame in `wait1`. That agrees with the old notes' result for the indexed server
(run V, flat cost per remap). A repeat with the index off and `/tmp` empty would separate the two.

**The presenting thread's 16.9 ms is all `WaitForSingleObject` with an infinite time-out**, 6.7
calls a frame, spread over nine handles created next to each other (h0 to h8, consecutive handle
values). The largest single handle holds 4.1 ms a frame. No HLE span and no Sleep appears on that
thread. So with nothing drawn, the presenting thread spends about nine tenths of the frame waiting
for signals from other title threads. Which threads signal those handles, and what they are doing
meanwhile, is unmeasured. Summed over all threads, the shim's own costs in that window are
descriptor views 12.3 ms, recording 7.3 ms and the definitions lock 5.7 ms a frame; whether those
sit on the threads the presenting thread waits for is the next thing to measure.
