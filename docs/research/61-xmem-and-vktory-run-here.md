# 61. VIctory-xmem and VKtory run on the RX 6800 (2026-11-30 evening)

Fork runs were approved for this comparison. One run per setting, the player at the
porch-area spot of tessera's live runs, 1920x1080 output. Logs outside the tree: `<work>/xmem/run/`,
`<work>/vktory/runs/`. Labels: **measured** (log or overlay named), **guess**.

## VIctory-xmem `cd811c1`

Local changes (uncommitted in the fork tree): `stand_in` off unless `VICTORY_STAND_IN=1`
(`crates/victory-gpu/src/descriptor/host.rs`, research/60); `run.conf` points at GE-Proton10-33.

- **System Wine 11.20 fails at `cd811c1`** (measured, two starts): `virtual.c:1502: create_view: Assertion
  'view->protect & VPROT_SYSTEM'` about 1 s in. `WINEDEBUG=+virtual`: `NtAllocateVirtualMemoryEx` with an
  address requirement gets 0x127000000-0x12b400000 as free while a view exists at 0x127730000. At `5a60834` the same
  Wine reached the first screen (research/39). The old Wine 11.20 prefix is kept as `<work>/xmem/prefix-wine1120`.
- **GE-Proton10-33 works.** Fresh prefix; shaders 25,694 (195 not translated, 118 s); pipeline warm-up 60,681 in
  370 s, 0 failures.

| Run | Setting | World periods | fps mean / best | at the porch (overlay) | dropped |
|---|---|---:|---|---|---|
| 1 | RT on (default) | 39 | 16.3 / 19.1 | 18.8 fps, 53.1 ms, GPU 51.8 ms, 7,267 draws | 0 |
| 2 | `VICTORY_BVH_BUILDER=0` | 35 | 23.9 / 27.6 | 28.8 fps, 34.7 ms, GPU 34.7 ms, 5,353 draws | ~330 a period |

- Lit world, no crash in either run, 0 amdgpu fault lines. The research/39 crash did not come back (also changed:
  commit and runtime, so not a proof of research/60's cause).
- xmem's own lines (run 1): `title_room_ms=0 title_present_ms=0 title_drain_ms=0 unmet_waits=0`; 79,394 list calls
  a frame translated in 202.8 ms of CPU over 10 threads; the frame is GPU-bound.
- System RAM 24.8 of 31.3 GB used in run 1.
- Against tessera live36 (196-198 ms, about 5 presents a second, unlit): xmem is about 4-5x faster here and draws
  the lit picture. **The CPU/memory bottleneck tessera was started to remove is already removed in xmem on this card.**
- The DualSense was not seen (only keyboard and mouse): Wine's hidraw path does not make it an XInput pad. winebus
  `DisableHidraw=1`, `Enable SDL=1` are now set in the xmem prefix; not yet tried in a run.

## VKtory `1867bc2`

Local changes (uncommitted): descriptor buffers 32 → 128 bytes in `greenfield/vkback/src/lib.rs` (`Blob`,
`PendingWrite`, `queue_write`) and `descjob.rs` (`Job::Bytes`); `vktory.conf` (git-ignored).

- **GE-Proton10-33 cannot load the unixlib** (measured): `NtQueryVirtualMemory` class 1002 → `0xc0000003`; the
  title then runs VKtory's leftover D3D12 path. **System Wine 11.20 loads it**, through a stand-in Proton folder
  (`<work>/vktory/wine1120/files/bin` → `/usr/bin`) and its own prefix (`<work>/vktory/wine1120-prefix`).
- **umem runs on RDNA2** (measured): capture-replay sparse window placed, 7.2 GB pool, 0 errors. This answers
  research/58's open probe.
- **RDNA2 descriptor sizes break vkback** (measured): `descriptor of 64 bytes` (lib.rs:3278), then `range end index
  64 out of range for slice of length 32` (lib.rs:1088). RADV here: sampled image 64, combined image sampler 96,
  storage image 32 (`vulkaninfo`). With 128-byte buffers the renderer runs.
- Run 3 (save loaded, `AUTOPRESS=0`): intro at the title's 30 fps; on entering the world it waited 370.62 s for
  1,633 pipelines (empty shader store), then segfaulted 2 s later (exit 139, core dump of `wine-preloader`,
  17:11:35; the top frames are in an unnamed DSO, not symbolized). No world fps measured. Cause not established.
- Also seen: 3 "rule-32" errors (a compute pipeline whose lane branches stayed per lane).

## What follows (guesses until decided)

- On this card xmem is the working base: lit, 16-24 fps, GPU-bound. tessera's remaining value is tools and RDNA2
  data, unless the user decides otherwise.
- VKtory needs a symbolized core (or `RUST_BACKTRACE` output from the unix side) before more runs; its second run
  should start with a filled shader store.
- Open issues: xmem on Wine 11.20 (`create_view` assertion) and the `stand_in` copy. VKtory assumes 32-byte
  descriptors and its unixlib fails to load under Proton 10.
