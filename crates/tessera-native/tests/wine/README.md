# Wine end-to-end tests of tessera-native

Three small Windows programs (C, mingw) that load `tessera_native.so` as a Wine unix library (the way
`experiments/rust-unixlib` does) and call its entries. All dates 2026-11-28, RX 6800 (RADV), game not
running, `target-remap` Wine.

| Program | What |
|---|---|
| `pool_test.c` | Phases A to E below. Prints a line per fact and `RESULT: PASS` or `RESULT: n FAILURES`. |
| `pool_test_old.exe` is `pool_test.c` built with `-DOLD_READ=1` | The alias read of run 1 (see "Run 1 alias failure"). Fails on purpose. |
| `fault_test.c` | Cost of a fault on a pool page whose protection the Linux side changed. |

## Build and run

```
crates/tessera-native/tests/wine/build.sh        # builds into target/wine-test/ (git-ignored)
cd target/wine-test
WINEPREFIX="${WINEPREFIX:-${TESSERA_WORK:?set TESSERA_WORK}/prefix}" WINEDEBUG=-all timeout 180 \
  "$TESSERA_WORK/target-remap/bin/wine" ./pool_test.exe
```

Do not run it while the game runs. The run starts a wineserver of the `target-remap` build if none is up;
it is not stopped by the test. One run of `pool_test.exe` takes about 40 s (it writes and checksums 256 MiB
in the PE program).

## What `pool_test.exe` does

- A: 320 MiB of class S in chunks of 64 MiB with the sparse mirror over a `VirtualAlloc` area (B); 256
  shuffled pages and an alias in another area; coherence both ways; `VirtualQuery`; a batch of records.
- B: 4,096 shuffled pages (from 4 chunks) and an alias in the mirrored area; the GPU reads all of them
  through the sparse buffer (unix entry `pool_selftest`, mode 0, four copies of 64 MiB) and the checksum
  is compared with the PE side's; the GPU writes 256 pages through the sparse buffer (mode 1) and the PE
  side compares what it reads.
- C: `VirtualProtect`, `VirtualQuery`, `VirtualFree(MEM_DECOMMIT)` and `VirtualFree(MEM_RELEASE)` over
  ranges with live pieces. The witnesses are `/proc/<linux pid>/maps` (read through
  `Z:\proc\<pid>\maps`; `/proc/self` would be the Wine server's, because Wine opens files through its
  server) and a GPU read through the sparse buffer.
- D: `mprotect` from the Linux side (entry `pool_protect`), 10,000 calls, three runs, 1 and 16 pages,
  with and without a second PE thread running `VirtualAlloc` + `VirtualFree` in a loop.

## Measured results (run of 2026-11-28, `pool_test.exe`)

C, what Wine does (each line is from the run's output):

| Call on a range of 16 pool pieces (1 MiB) | maps afterwards | Pieces survive |
|---|---|---|
| `VirtualQuery` | n/a: "committed, read-write, private", region of the whole 136 MB `VirtualAlloc` | yes |
| `VirtualProtect(PAGE_READONLY)` | `r--s /dmabuf:` | yes: GPU reads the same bytes |
| `VirtualProtect(PAGE_NOACCESS)` | `---s /dmabuf:` | yes |
| `VirtualProtect(PAGE_READWRITE)` | `rw-s /dmabuf:` | yes: CPU reads the old bytes, a CPU write reaches the GPU |
| `VirtualFree(MEM_DECOMMIT)` | one `---p (anonymous)` mapping over the whole 1 MiB | **no** |
| then `VirtualAlloc(MEM_COMMIT)` | `rw-p (anonymous)`, reads zeros; a GPU write is not seen | **no** |
| `VirtualFree(MEM_RELEASE)` of an allocation that holds pieces | `---p (anonymous)` over the whole allocation (Wine keeps the address space reserved) | **no** |
| `VirtualAlloc` at the freed address again | `rw-p (anonymous)`, reads zeros | **no** |

- The GPU side does not care: after decommit and after release the sparse binds and the pool pages are
  unchanged and the GPU still reads the old bytes. The pool still lists the slots as mapped
  (`pool_free` of their pages is refused). So after Wine destroys pieces, the pool and Wine disagree
  until the shim tells the pool.
- `pool_unmap` with `UNMAP_RESTORE_READ_WRITE` or no flag would map anonymous memory over the slots with
  `MAP_FIXED`; after `MEM_RELEASE` that would overwrite whatever Wine had put at the address since. Entry
  flag `UNMAP_FORGET` (new, ABI 2) drops the slots and queues the sparse unbinds without touching the
  address space; the run shows Wine's anonymous memory still in place afterwards.
- After a decommit and a recommit, `pool_map` of the same pages over the range restores the pieces
  (`rw-s /dmabuf:`, a GPU write is seen again).
- Consequence for decision D3 (measured, not a guess): `VirtualProtect` can be passed to Wine. Decommit
  and release over pool ranges cannot: the shim has to catch `VirtualFree`, answer it itself (or run it
  and then re-map or forget the slots).

B: `pool_map` of 4,096 shuffled pages: 12.0 ms (2.9 us a page); the first flush of 4,097 pending binds:
180.9 ms; all 4,096 pages read through the sparse buffer by the GPU: all four checksums equal; the alias
slot reads as slot 0; the GPU write of 256 pages is seen by the CPU.

D, microseconds a call (`mprotect` on pool pages, three runs; "inside the entry" is a loop of 10,000
calls in the unix library, "per entry call" is one entry call from the PE side per change):

| Pages | Second thread | Inside the entry | One entry call per change |
|---|---|---|---|
| 1 | no | 2.02 / 1.85 / 1.84 | 2.16 / 2.19 / 2.11 |
| 16 | no | 17.40 / 17.50 / 17.20 | 17.82 / 17.66 / 17.48 |
| 1 | yes | 3.87 / 3.87 / 3.69 | 3.91 / 4.12 / 4.02 |
| 16 | yes | 19.75 / 19.09 / 19.55 | 19.92 / 19.34 / 20.70 |

The 16 pages are 16 separate mappings (shuffled pool pages), so a change touches 16 areas of the kernel's
map; the cost grows about linearly. The old design measured 34 us a change through Wine. The second
thread did 43,680 `VirtualAlloc`/`VirtualFree` pairs during the second half.

## Faults: `fault_test.exe`

A page of a pool mapping is set to no-access by `mprotect` from the unix library (Wine's own view still
says "committed, read-write"), the PE thread writes it, a vectored exception handler restores the
protection and the write is retried. Each number is one loop: change, fault, handler, retry. 1,000 loops
a run, three runs, microseconds:

| Protection changed by | Second thread | us a loop |
|---|---|---|
| direct `mprotect` in the unix library | no | 7.0 / 6.9 / 6.9 |
| `VirtualProtect` (control) | no | 9.1 / 8.1 / 8.1 |
| direct `mprotect` | yes (22,005 pairs) | 27.0 / 32.6 / 30.7 |
| `VirtualProtect` (control) | yes | 39.6 / 44.4 / 48.7 |

- Wine delivers the fault to the exception handler although its own table says the page is accessible: it
  did not loop. All 1,000 faults of every run were seen (the program prints a line if not).
- The old design's 230 us a fault (with another thread changing the address space) is not reproduced
  here: with a second thread churning the address space the loop is 27 to 33 us. The old figure came
  from another mechanism (write-watch on the title's own pages); this test does not show why it was
  larger.

## Run 1 alias failure: the cause

Run 1 of 2026-11-28 printed `write 0xfeedbeef through the alias, read slot 0: 0` and one failure; run 2
passed after the read was made `volatile`. The cause is the compiler, not coherence. Measured:

- `x86_64-w64-mingw32-gcc -O2 -DOLD_READ=1` (volatile store through the alias, plain read of slot 0). The
  generated code, from `objdump -d -M intel`:

  ```
  mov    eax,0xfeedbeef
  mov    rsi,QWORD PTR [rbp+0x38]            ; the read of slot 0, word 7, is first
  lea    rcx,[rip+0x3d3f]
  mov    QWORD PTR [rbp+0x1000038],rax       ; the store through the alias comes after it
  mov    rdx,rsi
  call   printf
  ```

  The alias is `area + 256 * 64 KiB`, the same base pointer with another constant offset, so GCC
  proves the two accesses do not overlap and moves the plain load above the store. The load sees what
  the page held before (zero). `-DOLD_READ=2` (plain store too) gives the same order. The built default
  (`volatile` read) has the store first, then the load.
- `pool_test_old.exe` (OLD_READ=1) run 12 times: 12 times `read slot 0: 0` and `RESULT: 1 FAILURES`.
  `pool_test.exe` run 12 times: 12 times `0xfeedbeef` and `RESULT: PASS`. Same library, same pool, same
  machine; only the C read differs.
- In the old build the alias read of slot 256 and all other coherence checks passed, and the new build
  also passed the GPU round trip through the alias. So no coherence problem with the alias was seen.
  Not measured: whether a store buffer or cache could ever show a stale alias read on this x86 CPU for
  a read in program order (the hardware keeps one physical page behind both mappings and x86 does not
  reorder a load above an earlier store to the same physical address, so none is expected, but that is a
  statement about the architecture, not a measurement here).
