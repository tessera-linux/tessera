# 51. VIctory-xmem at 2773fdf: what changed, and what bears on tessera's exposure fault (2026-11-29, read-only scout)

Labels: **sourced** (fork file:line at `2773fdf`), **guess**. A scouting agent ran only `git fetch`/`git pull`; nothing
was built or run. `5a60834..2773fdf` is one commit ("some offline mining", 2026-11-29): 230 files, +35,229/-41,492.

## Claims (sourced, not verified here)
- README.md:9-12: "About 44 fps at 1080p (Series X profile, ray tracing off) on the one machine tested: Ryzen 9 5950X,
  32 GB, RX 9070 XT, Arch, Wine 11.22" (heading "Status (2026-11-27)"). No CPU-per-frame figure. This machine
  (5600X, RX 6800) ran an older commit and crashed in vkd3d-proton before gameplay (research/39).
- The commit removes the README's "Broken: the main character's face skin" and `SAFE=1` rows.

## Shared memory (sourced)
- Same design as research/49 A, refined: `um::alias` um.rs:848, `mirror_piece` um.rs:1137, `covers` um.rs:333,
  `placeable` um.rs:1210. New `um/lazy.rs` (829 lines) keeps per-page bind state (BOUND/REAL/BUSY/HELD/EAGER/SEEN,
  lazy.rs:4-9) and counters (lazy.rs:24-41). The Mesa patch adds a `shown` tree beside `aliases`.

## Read-back ordering (sourced) — the part that matters now
- The title copies its 5x1 and 1x1 RGBA32F exposure targets to buffers it reads (list.rs:1046-1051); the fork records the
  copy into a host buffer (list.rs:1230-1291) and lands the rows in `read_backs()` (host.rs:3266-3300).
- **Order:** read-backs land **before** the title is told the work is done: waited submissions land first, then the
  deferred bottom-of-pipe writes (host.rs:4220-4224: "a value written at the bottom of the pipe may be what tells the title
  that they are there"); flights sent ahead land per list before `card_done` (host.rs:3652-3659). A flight that did not
  land first made "the title read a buffer nobody wrote" (host.rs:3256-3265).
- No clamp, ping-pong or floor handling for exposure exists in the fork; it does not explain a 0.000001 on one parity.
- `PS_CalculateExposure` (lightprobe.rs:7-20): exposure moves toward a target at 0.65 of the difference a second, frame
  time capped at 1/15 s, between title-set bounds; inputs at table 1 slots +1 (average luminance) and +2 (previous
  exposure) (lightprobe.rs:62-63), matching research/50.
- Probe: `VICTORY_LIGHT_PROBE=<csv>` copies the exposure inputs on the GPU into a ring read a few frames later
  (lightprobe.rs:1-35, draw.rs:4315-4321); `capture.rs:1257-1262` logs 1x1/5x1 float target texels.

## For tessera
- **Guess, cheapest to check:** tessera's live path releases the title at submit and replays the title's bottom-of-pipe
  stores (its "done" signals) from the shim, while `TESSERA_LIVE_READBACK` lands after the renderer's fence wait
  (research/46, the read-back agent's report). If the title's fence or bottom-of-pipe value arrives before our landing,
  the title reads an unlanded buffer on that frame; with two read-back buffer pairs alternating (research/50), one
  parity could lose the race every time. Wrong if: landing before any title-visible completion signal leaves live25's
  0.000001 on one parity.
- A GPU-side probe ring of the two average-luminance values per present would show whether the bad value is already in
  the GPU result (upstream) or only in what the title reads (ordering).
