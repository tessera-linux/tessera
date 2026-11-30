# rust-unixlib: a Rust cdylib as a Wine unix library (questions 1 and 2 of research/04)

`src/lib.rs` is a Rust `cdylib` (std only, no crates) that exports `__wine_unix_call_funcs`
(`[extern "C" fn(*mut c_void) -> u32; 9]`). Entries: add, tid, noop, worker start/join (a plain
`std::thread`), ring consumer start/wake/join. `pe/probe.c` is the PE caller (C, mingw). It loads the library the
way export_helper.c is loaded (NtQueryVirtualMemory MemoryWineLoadUnixLibByName = 1002, then
`__wine_unix_call_dispatcher`).

## Build

    ./build.sh            # OUT=<dir> to choose the output dir (default ./out); CARGO_TARGET_DIR is honoured
    # produces $OUT/tessera_probe.so and $OUT/probe.exe

## Run (one sample each; nothing else was started by this test; game was not running)

    cd $OUT
    WINEPREFIX="${WINEPREFIX:-${TESSERA_WORK:?set TESSERA_WORK}/prefix}" WINEDEBUG=-all timeout 120 \
      "$TESSERA_WORK/target-remap/bin/wine" ./probe.exe
    ... probe.exe leak     # leaves the native worker running and exits the PE process

## Output, run 1 (exact)

```
target-remap wineserver started (VICTORY_WINE_VIEW_INDEX=0)
load unix library: status 0
Q1 add(40,2): status 0 out 42
Q1 tid: status 0 linux tid 237868 pid 237868; Windows GetCurrentThreadId 36 GetCurrentProcessId 32
Q2a worker_start: status 0
Q2a worker: linux tid 237956 pid 237868 (caller tid 237868)
Q2a t=0.4s worker counter 4717, PE threads iters 375 374 373
Q2a t=0.8s worker counter 9425, PE threads iters 749 750 747
Q2a t=1.2s worker counter 14089, PE threads iters 1122 1126 1122
Q2a t=1.6s worker counter 18782, PE threads iters 1497 1502 1498
Q2a t=2.0s worker counter 23473, PE threads iters 1873 1876 1873
Q2a worker joined, rounds 23487, result matches PE recomputation: yes
Q2b noop unix call, 1,000,000 calls (rep 0): 6.9 ns per call
Q2b noop unix call, 1,000,000 calls (rep 1): 6.9 ns per call
Q2b noop unix call, 1,000,000 calls (rep 2): 6.9 ns per call
Q2b add unix call, 1,000,000 calls: 7.3 ns per call
Q2b (scale) GetCurrentThreadId, 1,000,000 calls: 1.6 ns per call
Q2c ring consumer thread: linux tid 238098
Q2c ring push (consumer spinning), 1,000,000 records of 64 B (rep 0): producer 43.4 ns/record, until all consumed 43.6 ns/record
Q2c ring push (consumer spinning), 1,000,000 records of 64 B (rep 1): producer 43.3 ns/record, until all consumed 43.5 ns/record
Q2c ring push (consumer spinning), 1,000,000 records of 64 B (rep 2): producer 43.2 ns/record, until all consumed 43.4 ns/record
Q2c ping-pong (spinning consumer), 200000 round trips: 150.4 ns per round trip
Q2d consumer slept 1 times so far
Q2d sleeping consumer, 2000 pushes after 2 ms idle: push->ack 52100 ns mean, 4553100 ns max; wake path (fence+check+unix futex wake) 35593 ns mean; consumer sleeps total 2000
ring: consumed 3202000, checksum nonzero 1
done
```

## Output, run 2 (second sample; only the lines that differ in meaning, from a build that added the cached-tail push)

```
Q2b noop unix call, 1,000,000 calls (rep 0): 7.0 ns per call
Q2b noop unix call, 1,000,000 calls (rep 1): 6.9 ns per call
Q2b noop unix call, 1,000,000 calls (rep 2): 6.9 ns per call
Q2c ring push with cached tail (rep 0): producer 30.1 ns/record, until all consumed 30.1 ns/record
Q2c ring push with cached tail (rep 1): producer 28.6 ns/record, until all consumed 28.6 ns/record
Q2c ring push with cached tail (rep 2): producer 29.4 ns/record, until all consumed 29.4 ns/record
Q2c ping-pong (spinning consumer), 200000 round trips: 133.0 ns per round trip
Q2d consumer slept 1 times so far
Q2d sleeping consumer, 2000 pushes after 2 ms idle: push->ack 6135 ns mean, 66400 ns max; wake path (fence+check+unix futex wake) 1411 ns mean; consumer sleeps total 2000
```

`probe.exe leak`: printed "Q2a worker: linux tid 254662 pid 254473 (caller tid 254473)", "leaving the worker running and
exiting"; the wine process ended with exit status 0 after 3.6 s wall time (no hang with the native thread alive).

Not tested: a Rust PE caller (see ../../docs/research/04-native-renderer-mechanics.md, question 1).
