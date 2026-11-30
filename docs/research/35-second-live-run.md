# 35. The second live run (2026-11-29, 02:20)

`RUN=live2 DATA=data-tessera-save MAX_PRESENTS=6000 PRESENT_EVERY=600 sh tools/run-tessera-live.sh`: native
backend, the title's own window, MangoHud, launcher defaults (guarded store, query cache, view index on), all
three picture fixes on. Log: `<work>/poc/runlive2-tessera-022024.log`. Claude ended it
through the Wine server after 240 s. Kernel log: 0 fault lines. One run.

## Measured

| Where | Presents | Frame time | Notes |
|---|---|---|---|
| Menus and loading | 420 to 720 | 77 to 99 ms (10 to 13 presents/s) | the null-renderer runs show 23 to 27 presents/s here |
| The load | 720 to 780 | 281 ms average, worst 2,344 ms | |
| Gameplay | 780 to 840 | 1,685 ms (0.6 presents/s) | 38.1 executes a frame |

- **Copy stage in the menus:** cumulative 43,139 ms over the first 600 presents, about 72 ms a present, at about 8
  draws a present. 1,797,146 slots read, of which 1,782,511 unchanged, 3,727 copied, 10,908 zero: about 3,000 slots
  (about 190 MiB) read and hashed per present to find 99 % unchanged.
- **Gameplay frame (ledger, presents 780 to 840):** 1,533 of 1,685 ms on the presenting thread is in `Execute`
  (the synchronous submission to the native side), 151 ms in `Signal`, 330 ms in `CopyPageMappingsBatchX` on
  other threads with 306 ms of that waiting for the submission-order lock. The native side prints its own
  breakdown only every 600 presents, so the split of the 1,533 ms between copy stage, pipeline builds, texture
  conversion and waiting for the card is NOT in this log.
- **Memory:** machine use rose from 11 GiB before launch to 25 GiB during the run (free 0 to 1 GiB, 5 to 6 GiB
  available); the title's resident size was 8.7 to 9.9 GiB at presents 780 and 840; video memory in use about
  8 GiB. Which part grew outside the title's resident figure is not measured.
- The window came up on the title's X11 drawable (one window). 4,770 draws issued in the first 600 presents,
  21 dropped while their pipelines were not built. Indirect clamp: 4,860 records, 0 emptied.
- The log ends with Wine exception-dispatch errors on two threads at the kill; not examined.

## Reported by the user during the run

- No 2D menus or other interface elements on the window (replay counterpart: `0x130c` flat, note 26 section 8).
- Sound present at first, then silent during the slow load.
- The reported rate was 1 fps before and in gameplay, with a black screen in gameplay (replay counterpart: the final image flat).

## What follows

1. The native side must print its per-period breakdown (copy stage ms and slots, pipeline builds, texture
   conversions, submit and wait) every 60 presents, as deltas, so one run says where a gameplay frame goes.
2. The copy stage cannot stay as it is: 72 ms a present in a menu. Candidates, to be measured against each other:
   skipping slots the title has not written (a write-tracking or dirty-range source), the shared pool
   (notes 31 to 34), or both.
3. The memory growth needs its own reading (pool 4,608 MiB, texture staging, the 33 MB picture files, shader
   containers) before a longer live run.
