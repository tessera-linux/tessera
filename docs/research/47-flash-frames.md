# 47. The flashing of live 21 and 22: what the pictures and frame times caught

In both runs (live 21 and 22 in `docs/STATE.md`), the player reported that black surfaces briefly turned
white and cloud outlines looked bluish, as if the colours had inverted. The flash lasted about a second
without a regular pattern. Did a saved picture or a frame time catch it?
No: no saved picture is inverted and every frame-time spike has another cause; CPU-only, script in `/tmp`.

## What survives of each run

**Measured** (`ls -la --time-style=full-iso <work>/tessera-data/live/`): the picture
folder is shared, files overwritten by name, never cleared; 77 PNGs, all 3840x2160. 22 carry live22
mtimes 19:26:11-19:28:38 (`present-000001`, `000060` ... `001260`, every 60th present); the other 55
belong to the afternoon runs (16:13, 17:01, 17:07, which saved every 10/20/50). **No file's mtime lies
between 19:13 and 19:26, so every live21 picture was overwritten by live22's same-named file**: both logs
wrote the same 22 names (`grep -c 'wrote .*present-'` = 22 in `poc/runlive21-tessera-191346.log` and
`poc/runlive22-tessera-192608.log`); the directory mtime 19:15 is live21's last new name (`000900`+).
Live21 left no CSV either (`poc/mangohud/` holds only `victory_2026-11-29_19-26-11.csv`); only its log survives.

## The pictures

**Measured** (external script `python3 -I <scratch>/flash_scan.py`: per PNG the mean Rec.709 luma and the fraction of
the lower half above 0.8): none of live22's 22 saves is inversion-like (that would read luma near 1 minus
the scene and a bright fraction near 1). The highest is `present-000420`, mean luma 0.585 with 0.250 bright
below; the 16:13 run has 0.399 at `000410` and 0.130 at `000430`, so a bright frame around there is the
title's own white transition. The 12 saves with an afternoon neighbour 10-12 presents away match it
(0.3243 at `000180` against 0.319/0.324). One save is fully black mid-run (`present-001080`, between
0.27 at `001020` and 0.34 at `001140`); the afternoon runs also saved black at scene cuts (`000310`,
`000580`) but never reached the world, so this one is unattributed - not the flash, which is bright, not
black. 9 of the 77 files share one md5 (static scenes repeat exactly); one second at world pace
(330-444 ms a present) is 2-3 presents, each flash with a ~3-5% chance of a save catching it
(arithmetic) - 22 windows missed it.

## The frame times (live22 CSV, row N = present N)

**Measured** (same script): 1297 rows, 160.1 s, median frametime 35.66 ms (MAD 3.73, min 25.0, max 2073.7).
Presents 1-900 run at 33-43 ms; from about 901 the median is 335-419 ms (the world present). 41 local
outliers (above twice the local median and median + 6 MAD), all with causes of their own:
- Save stalls: each of the 15 fast-regime saves is preceded by a 253-460 ms present (58, 118, 178, 238, 298,
  358, 418, 478, 538, 598, 658, 718, 778, 838, 898). The 4K readback and PNG encode of every 60th present
  stall the present before it; the saved presents themselves are normal (29-60 ms).
- Entry hitches: present 59 (2074 ms, boot) and 950/951 (1179/1579 ms, world entry); the rest are 80-140
  ms. An inverted frame costs no GPU time, so the CSV cannot name flash frames; the presenter dropped no
  window copy in either run (last counters "1258 shown, 1259 copies, 0 dropped"): no dropped-copy flash.

## What would tell an exposure fault from something else

The standing guess (`docs/STATE.md`, fault F2): the title meters exposure on the GPU and reads it back;
tessera never returns GPU results, so a stale value can drive the tonemap for a few presents - black to
white, hue-shifted edges, about a second at world pace, not periodic. A literal channel inversion would
darken the sky and lit surfaces, which were absent from the report. Over-exposure fits the observation better
(guess). Discriminators:
- In the render (exposure side) iff a picture saved from a flashing present is itself inverted/bright: the
  PNG is tessera's readback of the presented resource before the window copy (`live.rs:1192-1207`); a
  compositor or window fault (damage, colour space, stale buffer) flashes the screen while the PNG stays
  normal. So run the flashing stretch with `PRESENT_EVERY=1` (or 10) and compare.
- The three-frame card run of `research/26` section 6 (no game) already reproduces a white area when the
  exposure readback is wrong; it is the cheapest offline check of the fault class (sourced, `STATE.md`).
- A frame-time spike at a timed flash would point at the present path instead; live22 has none beyond the
  two causes above (measured). Per-run picture folders (or a run-stamped prefix) would keep both runs'
  evidence next time; not done here.
