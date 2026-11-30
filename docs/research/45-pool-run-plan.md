# 45. Plan: the first pool-bridge run, null renderer (2026-11-29)

Read-only note; the run itself needs the user's word. Labels: **measured** (command named), **code**
(file:line), **sourced** (note by number), **guess**. One run, one change; STATE.md next-steps item 3.
`POOL_CREATE` makes a Vulkan device on the card (sourced: 33 section 6), so the kernel check applies.

## 1. The command

```
RUN=pool1 POOL_XMEM=1 TESSERA_POOL_S_GIB=7 \
  TESSERA_POOL_NATIVE='Z:<work>\tessera-native\tessera_native.so' \
  sh tools/run-tessera-boot.sh
```
Beside it, another shell: `RUN=pool1 MAPS=1 sh tools/mem-sample.sh` (finds `victory.exe run`, samples
/proc and the scope every 2 s, counts /proc/\<pid\>/maps lines with MAPS=1; mem-sample.sh header).

Every switch, from the code:
- `POOL_XMEM=1` exports `TESSERA_POOL_XMEM=1` and `VICTORY_STREAM_NOTICE=0` (run-tessera-boot.sh:55-61).
  The facade reads the first at pool_bridge.rs:921; the second tells DirectStorage's raw and page-list
  writes apart as `title_memory_written(.., pages)` (xmem.rs:599-602, dstorage.rs:1611-1615).
- `TESSERA_POOL_S_GIB=7`: no default; without it the backend is the stub (pool_bridge.rs:869-871). 7 GiB
  covers the sections' 6.96 GiB (sourced: 34 section 4.1); the number is a guess (shortcut comment,
  pool_bridge.rs:863-864).
- `TESSERA_POOL_NATIVE=<Windows path>`: without it the facade takes `tessera_native.so` beside
  `victory.exe`, and none is there (measured: `ls` of `target-tessera/x86_64-pc-windows-msvc/diag/`)
  (pool_bridge.rs:873, pool_link.rs:123-127, unix.rs:333-346). Same form as the live launcher's
  `TESSERA_NATIVE_SO` (run-tessera-live.sh:67); libdxil-spirv sits beside it there (rpath `$ORIGIN`,
  build-native.sh:3).
- All else default: null backend (no `TESSERA_BACKEND`), the save copy (run-tessera-boot.sh:41),
  `VICTORY_LOG=info` (:46), scope MemoryMax 24G (:81). Log: `$W/poc/runpool1-tessera-<time>.log` (:32).

End it as every run (STATE.md "How to run things"): wineserver -k; the launcher then prints the summary (run-tessera-boot.sh:86-87).

## 2. What to read afterwards: how, expected, wrong if

Plain `grep` is rewritten on this machine: use `rtk proxy grep`. `<log>` is the path above.

1. Startup: `rtk proxy grep -n 'tessera-pool-bridge' <log>`. Expected: `on (TESSERA_POOL_XMEM=1),
   backend: ...` (pool_bridge.rs:931) and `pool made: 7 GiB class S, mirror 0x100000000 +
   0x10000000000` (:884). Wrong if `pool not made: ...` (:888): RADV refused the sparse dma-buf export
   — the unmeasured question of note 31 section 5; no overlay is then tested at all (pool_wired=0).
2. Counters: `rtk proxy grep -o 'pool_xmem=1[^;]*' <log> | tail -n 1`, printed into the
   `tessera-shim: presents=` line every 60 presents (diag.rs:358,378; keys at pool_bridge.rs:1042-1095),
   or the "pool bridge" block of `FROM_S=130 sh tools/run-summary.sh <log>` (run-summary.sh:107-122).

| Counter (pool_ prefix) | Expected | Wrong if |
|---|---|---|
| wired | 1 | 0: the stub; no overlay happened |
| notices, overlays, overlay_pages | rising; pages of order 1e5 (guess; the checkpoint holds 241,966 physical slots, sourced 34 section 5) | no pages overlaid: the bridge never reaches a view |
| checks, mismatch_copy, mismatch_race | checks = first overlays; both mismatches 0 | any mismatch_copy > 0 is 31 section 4(a) firing; mismatch_copy == checks is the overlay's memory kind (34 section 2.3, guess): the approach wrong as built |
| reoverlay_checks, section_changed, written_pages_on_pool_* | section_changed > 0 by design (page-list writes bypass the view, 34 section 0 item 1) | every count is a stale pool page: seed-once is wrong, remedies A/B of 34 section 1.4 are needed |
| batches_failed, batches_destructive, destroyed_pages − restored_pages | 0, 0, 0 | an mmap failure: destroyed minus restored pages the title then reads as zeros (33 section 3) |
| failed:\<reason\> | none | outside_mirror > 0 disproves the 2^40 mirror guess (31 section 3.1); other reasons name bridge-table gaps |
| bytes_on_wine / bytes_on_pool | most view bytes on the pool (bounds 41-72 % of buffer bytes, 90 % of slots, 34 section 3.3) | bytes_on_wine stays nearly all: overlays miss the physical-page views |
| unknown | small | large: title memory calls outside the console notices (31 defect 11) |
| seeded_zero_pages / seeded_nonzero_pages | nonzero dominant | many zero seeds: resident pool pages for untouched pages (34 section 4.3) |
| ledger `pool_bridge` ms and `pool_bridge#` calls per frame (ledger.rs:48, hooks.rs:102, run-summary.sh:188; cumulative `pool_bridge_ms` in the status line) | a few ms a frame, the order of today's 2.6 ms page-mapping total (measured: wait1 ledger, STATE.md; 34 section 6.2) | 31 section 4(b): remap cost past its 26.4 ms baseline figure, or the summary's bucket rate falls below the null runs' 30/s limiter (STATE.md) |

3. Machine memory — the pool does not show in the process's rss (sourced: 34 section 4.4):
   `grep -E '^(Shmem|MemTotal|MemAvailable|MemFree):' /proc/meminfo`, the sampler's mem_avail, cg_shmem
   and ev_oom columns. Expected: title peak at most 14.5 GiB plus other use (34 section 4.3),
   MemAvailable above 0. Wrong if MemAvailable reaches 0 with swap thrash or ev_oom_kill > 0: memory
   past the machine's 31 GiB.
4. Maps (the sampler's maps column): expected under about 285,000 lines against
   vm.max_map_count = 1,048,576 (measured: 34 section 5). Wrong if it climbs toward the limit.
5. Kernel: `journalctl -k -b --no-pager | grep -cE 'amdgpu.*(page fault|timeout|reset)'` prints 0.

## 3. Unbuilt or untested that this run depends on

- Nothing of the pool has run in Wine or in the title: the bridge was tested only against the fake pool
  on Linux, the real link only against a fake dispatcher (sourced: 33 sections 6 and 7).
- RADV's answer for the sparse dma-buf export, and SHADER_DEVICE_ADDRESS on a sparse buffer, are
  unmeasured; the ignored Vulkan tests that print them were never run (sourced: 31 sections 2 and 5).
- The pool-step agent could not run tools/build-native.sh or the full checks (sourced: 31 section 7).
  Measured now: victory.exe 16:51 and tessera-native/tessera_native.so 19:13 (`ls`), both newer than
  the pool commits 6609270..5be03d7 (git log, 01:34 to 02:08), so the binaries probably contain the pool
  code (guess); no run has verified the library answers INIT with ABI 4.
- The memory-kind question (process_vm_readv, /proc/self/mem, Read/WriteProcessMemory on the pool
  mapping) is unmeasured (sourced: 34 section 2.3, 33 section 7); the one-allocation native check of
  34 section 7 item 5 was not run.
- Pool size, mirror range and merging of adjacent pool mappings are guesses (sourced: 33 section 6,
  34 section 5). DirectStorage page-list writes are counted, not repaired (34 section 1); the title's
  VirtualAlloc outside the console calls is not noticed (31 defect 11).
- POOL_STATS (ABI entry 17) is wired but never printed: `backend_stats` has no caller (measured: grep;
  pool_bridge.rs:760) — pool-side bytes only from /proc.
- The rebind-against-in-flight rule is not built (sourced: 31 section 1 row 9); the null renderer
  submits nothing, so this run cannot test it. Keep TESSERA_BACKEND unset (two INITs in one process:
  untested, sourced 33 section 6). VICTORY_DSTORAGE_LOG stays off (34 section 7 item 1: a separate
  run, and its file may hold title data).
